//! 文件之間的連結。對應 documents/links.py。每個版本都記下它連到哪些文件、用了哪些圖片和影片。

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::LazyLock,
};

use axum::extract::State;
use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Map, Value, json};
use sqlx::{AssertSqlSafe, PgConnection, PgPool};
use uuid::Uuid;

use crate::{
    App, covers,
    documents::{self, VISIBLE},
    input::python_id,
    text::is_space,
    users::{Role, User},
    visit::Visit,
    web::{self, Answer, Error, Id, Query},
};

static TARGET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new("(?i)/(?:app/docs|read|articles)/([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})").expect("固定的規則")
});
pub static VIDEO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("/api/videos/([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})/").expect("固定的規則"));

/// ``` 或 ~~~ 圍起來的區塊在哪裡；沒有結束的一直到最後。
fn fences(text: &str) -> Vec<Range<usize>> {
    let fence = |line: &str| {
        let inner = line.trim_start_matches(' ');
        let mark = inner.chars().next().filter(|c| line.len() - inner.len() <= 3 && matches!(c, '`' | '~'))?;
        let length = inner.chars().take_while(|&c| c == mark).count();
        (length >= 3).then(|| (mark, length, inner[length..].to_string()))
    };
    let mut found = Vec::new();
    let mut open: Option<(char, usize, usize)> = None;
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let (content, ends) = line.strip_suffix('\n').map_or((line, false), |content| (content, true));
        match (open, fence(content)) {
            (None, Some((mark, length, _))) if ends => open = Some((mark, length, at)),
            (Some((mark, length, start)), Some((this, count, rest)))
                if this == mark && count >= length && rest.trim_start_matches(['`', '~']).trim_matches([' ', '\t']).is_empty() =>
            {
                open = None;
                found.push(start..at + content.len());
            }
            _ => {}
        }
        at += line.len();
    }
    found.extend(open.map(|(_, _, start)| start..text.len()));
    found
}

/// `…` 在哪裡：兩邊的反引號要一樣多。
fn codes(text: &str) -> Vec<Range<usize>> {
    let bytes = text.as_bytes();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let length = bytes[at..].iter().take_while(|&&b| b == b'`').count();
        if length > 0 {
            runs.push((at, length));
        }
        at += length.max(1);
    }
    let mut by_length: HashMap<usize, Vec<usize>> = HashMap::new();
    for (index, (_, length)) in runs.iter().enumerate() {
        by_length.entry(*length).or_default().push(index);
    }
    let mut found = Vec::new();
    let mut index = 0;
    while index < runs.len() {
        let (start, length) = runs[index];
        let closing =
            |wanted: usize| by_length.get(&wanted).and_then(|list| list.get(list.partition_point(|&other| other <= index)).copied());
        match (1..=length).rev().find_map(|wanted| closing(wanted).map(|end| (wanted, end))) {
            Some((wanted, end)) => {
                found.push(start + length - wanted..runs[end].0 + wanted);
                index = end + 1;
            }
            None => index += 1,
        }
    }
    found
}

/// 把找到的每一段換成別的文字。
fn replaced(text: &str, parts: Vec<Range<usize>>, with: impl Fn(&str) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for part in parts {
        out.push_str(&text[copied..part.start]);
        out.push_str(&with(&text[part.clone()]));
        copied = part.end;
    }
    out + &text[copied..]
}

/// 程式碼換成一樣長的空白，換行留著，位置和行號才不會變。
pub fn masked(text: &str) -> String {
    let blank = |part: &str| part.bytes().map(|byte| if byte == b'\n' { '\n' } else { ' ' }).collect();
    let text = replaced(text, fences(text), blank);
    replaced(&text, codes(&text), blank)
}

/// Markdown 裡連到的文件，依出現的順序；程式碼裡的不算。`hosts` 是這個網站的網域。
fn linked_ids(text: &str, hosts: &HashSet<String>) -> Vec<Uuid> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let text = replaced(&text, fences(&text), |_| "\n".into());
    let text = replaced(&text, codes(&text), |_| " ".into());
    let mut found = Vec::new();
    for (id, _) in targets(&text, hosts) {
        if !found.contains(&id) {
            found.push(id);
        }
    }
    found
}

/// 每一個連到文件的網址，以及它從哪裡開始。
pub fn targets(text: &str, hosts: &HashSet<String>) -> Vec<(Uuid, usize)> {
    let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '/';
    let mut found = Vec::new();
    for target in TARGET.captures_iter(text) {
        let Some(whole) = target.get(0) else { continue };
        if !text[whole.end()..].chars().next().is_none_or(|c| "/?#)>\"'".contains(c) || is_space(c)) {
            continue;
        }
        let before = &text[..whole.start()];
        let host_start = before.char_indices().rev().take_while(|(_, c)| !is_space(*c) && !"/)<>\"'".contains(*c)).last().map(|(at, _)| at);
        let origin = host_start.and_then(|at| {
            let scheme = ["https://", "http://"].into_iter().find(|scheme| {
                at.checked_sub(scheme.len()).and_then(|from| before.get(from..at)).is_some_and(|found| found.eq_ignore_ascii_case(scheme))
            })?;
            (!before[..at - scheme.len()].ends_with(is_word)).then(|| (&before[at..], at - scheme.len()))
        });
        let start = match origin {
            Some((host, _)) if !hosts.contains(&host_name(host)) => continue,
            None if before.ends_with(is_word) => continue,
            Some((_, start)) => start,
            None => whole.start(),
        };
        if let Ok(id) = Uuid::parse_str(&target[1]) {
            found.push((id, start));
        }
    }
    found
}

fn host_name(place: &str) -> String {
    let place = place.rsplit('@').next().unwrap_or("");
    let name = match place.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(""),
        None => place.split(':').next().unwrap_or(""),
    };
    name.to_lowercase()
}

/// 記下一個 Markdown 版本用到的圖片、影片和連結。圖片和影片只算自己文件的。
pub async fn record(app: &App, db: &mut PgConnection, document: Uuid, version: Uuid, text: &str) -> sqlx::Result<()> {
    let ids = |rule: &Regex| -> Vec<Uuid> { rule.captures_iter(text).filter_map(|found| Uuid::parse_str(&found[1]).ok()).collect() };
    for (sql, ids) in [
        (
            "INSERT INTO documents_versionimage (version_id, image_id)
             SELECT $1, id FROM documents_documentimage WHERE document_id = $2 AND id = ANY($3) ON CONFLICT DO NOTHING",
            ids(&covers::REFERENCE),
        ),
        (
            "INSERT INTO documents_versionvideo (version_id, video_id)
             SELECT $1, id FROM documents_documentvideo WHERE document_id = $2 AND id = ANY($3) ON CONFLICT DO NOTHING",
            ids(&VIDEO),
        ),
        (
            "INSERT INTO documents_versionlink (version_id, target_id)
             SELECT $1, t.id FROM unnest($3::uuid[]) WITH ORDINALITY AS t(id, at) WHERE t.id <> $2 ORDER BY t.at ON CONFLICT DO NOTHING",
            linked_ids(text, &app.config.host_names()),
        ),
    ] {
        if !ids.is_empty() {
            sqlx::query(sql).bind(version).bind(document).bind(ids).execute(&mut *db).await?;
        }
    }
    Ok(())
}

type Summary = (Uuid, String, String, Option<Uuid>, Option<String>, DateTime<Utc>);

fn summary((id, title, format, category, name, updated): &Summary) -> Value {
    json!({ "id": id, "title": title, "format": format, "category": category, "category_name": name, "updated_at": web::time(*updated) })
}

/// 每個 id 的狀態：ok、trashed 或 missing。只有看得到回收桶的人知道裡面文件的標題。
async fn resolve(pool: &PgPool, ids: &[Uuid], user: &User) -> sqlx::Result<Map<String, Value>> {
    let visible = documents::visible_to(pool, user).await?;
    let sql = |trashed: &str| {
        AssertSqlSafe(format!(
            "SELECT d.id, d.title, d.format, d.category_id, c.name, d.updated_at
             FROM documents_document d LEFT JOIN documents_category c ON c.id = d.category_id
             WHERE d.id = ANY($1) AND {trashed} d.is_trashed AND {visible}"
        ))
    };
    let found: Vec<Summary> = sqlx::query_as(sql("NOT")).bind(ids).fetch_all(pool).await?;
    let trashed: Vec<Summary> = sqlx::query_as(sql("")).bind(ids).fetch_all(pool).await?;
    let mut states = Map::new();
    for id in ids {
        let mut state = Map::new();
        let mut status = "missing";
        if let Some(row) = found.iter().find(|row| row.0 == *id) {
            status = "ok";
            state.extend(summary(row).as_object().cloned().unwrap_or_default());
        } else if let Some(row) = trashed.iter().find(|row| row.0 == *id) {
            status = "trashed";
            if user.role != Role::Viewer {
                state.insert("title".into(), json!(row.1));
            }
        }
        state.shift_insert(0, "status".into(), json!(status));
        states.insert(id.to_string(), Value::Object(state));
    }
    Ok(states)
}

const LINKS_TO: &str =
    " EXISTS (SELECT 1 FROM documents_versionlink l WHERE l.version_id = d.current_version_id AND l.target_id = ANY($1)) ";

pub async fn of_document(State(app): State<App>, visit: Visit, Id(id): Id) -> Answer {
    let pool = &app.pool;
    documents::require(pool, VISIBLE, id).await?;
    let sources: Vec<Summary> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT d.id, d.title, d.format, d.category_id, c.name, d.updated_at
         FROM documents_document d LEFT JOIN documents_category c ON c.id = d.category_id
         WHERE NOT d.is_trashed AND {VISIBLE} AND {LINKS_TO} AND d.id <> ALL($1) ORDER BY d.updated_at DESC"
    )))
    .bind([id])
    .fetch_all(pool)
    .await?;
    let targets: Vec<Uuid> = sqlx::query_scalar(
        "SELECT l.target_id FROM documents_versionlink l JOIN documents_document d ON d.current_version_id = l.version_id
         WHERE d.id = $1 ORDER BY l.id",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    let outgoing = resolve(pool, &targets, &*visit.member()?).await?;
    let outgoing = outgoing.into_iter().map(|(id, state)| {
        let mut body = json!({ "id": id });
        if let (Value::Object(body), Value::Object(state)) = (&mut body, state) {
            body.extend(state);
        }
        body
    });
    web::ok(json!({ "incoming": sources.iter().map(summary).collect::<Vec<_>>(), "outgoing": outgoing.collect::<Vec<_>>() }))
}

fn asked(query: &Query) -> Result<Vec<Uuid>, Error> {
    let given: Vec<&str> = query.text("ids").split(',').filter(|id| !id.is_empty()).collect();
    let ids: Option<Vec<Uuid>> = given.iter().map(|id| python_id(id)).collect();
    match ids {
        Some(ids) if (1..=200).contains(&given.len()) => {
            let mut seen = HashSet::new();
            Ok(ids.into_iter().filter(|id| seen.insert(*id)).collect())
        }
        _ => Err(Error::Invalid(json!({ "ids": "請提供 1 至 200 個文件 id。" }))),
    }
}

pub async fn states(State(app): State<App>, visit: Visit) -> Answer {
    web::ok(Value::Object(resolve(&app.pool, &asked(&visit.query())?, &*visit.member()?).await?))
}

/// 移到回收桶以前：每一份有多少其他文件連過來。
pub async fn incoming(State(app): State<App>, visit: Visit) -> Answer {
    let ids = asked(&visit.query())?;
    let counts: Vec<(Uuid, i64)> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT l.target_id, count(DISTINCT d.id) FROM documents_document d JOIN documents_versionlink l ON l.version_id = d.current_version_id
         WHERE NOT d.is_trashed AND {VISIBLE} AND l.target_id = ANY($1) AND d.id <> ALL($1) GROUP BY l.target_id"
    )))
    .bind(&ids)
    .fetch_all(&app.pool)
    .await?;
    let count = |id: &Uuid| counts.iter().find(|(target, _)| target == id).map_or(0, |(_, count)| *count);
    web::ok(Value::Object(ids.iter().map(|id| (id.to_string(), json!(count(id)))).collect()))
}

/// 這個版本連到、而且成員打得開的文件。
pub async fn readable_targets(pool: &PgPool, version: Uuid) -> sqlx::Result<Vec<Uuid>> {
    sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT d.id FROM documents_document d WHERE NOT d.is_trashed AND {VISIBLE}
            AND d.id IN (SELECT target_id FROM documents_versionlink WHERE version_id = $1)"
    )))
    .bind(version)
    .fetch_all(pool)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "11111111-1111-4111-8111-111111111111";
    const B: &str = "22222222-2222-4222-8222-222222222222";

    fn found(text: &str) -> Vec<String> {
        let hosts = HashSet::from(["my.site".to_string()]);
        linked_ids(text, &hosts).iter().map(Uuid::to_string).collect()
    }

    #[test]
    fn links_in_code_do_not_count() {
        assert_eq!(found(&format!("[a](/app/docs/{A}/) `/read/{B}/`")), [A]);
        assert_eq!(found(&format!("```\n/read/{A}/\n```\n/read/{B}/")), [B]);
        assert_eq!(found(&format!("~~~\n/read/{A}/\n```\n/read/{B}/")), [""; 0]);
        assert_eq!(found(&format!("``a` /read/{A}/ `` ` /read/{B}/")), [B]);
        assert_eq!(found(&format!("```/read/{A}/")), [A]);
    }

    #[test]
    fn only_this_site_counts() {
        assert_eq!(found(&format!("https://My.Site:8080/articles/{A}?x (https://other.site/read/{B}/)")), [A]);
        assert_eq!(found(&format!("x/read/{A}/ /read/{B}x /reads/{B}/ 中/read/{B}/")), [""; 0]);
        assert_eq!(found(&format!("</read/{}#a>", A.to_uppercase())), [A]);
    }
}
