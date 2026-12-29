//! 失效連結：連到這個網站的文件、圖片和影片，但已經打不開的；以及只有舊版本還在用的檔案。對應 documents/linkcheck.py。
//! 只讀不改，也不會連到外部的網址。

use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

use axum::extract::State;
use regex::Regex;
use serde_json::{Map, Value, json};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

use crate::{
    App, covers,
    documents::{self, VISIBLE},
    files, links,
    text::is_space,
    users::User,
    visit::Visit,
    web::{self, Answer, Error},
};

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Document,
    Image,
    Video,
}

impl Kind {
    fn name(self) -> &'static str {
        ["document", "image", "video"][self as usize]
    }

    fn label(self) -> &'static str {
        ["文件", "圖片", "影片"][self as usize]
    }
}

/// 一個連到這個網站的網址，和它在內容裡的位置。
type Reference = (Kind, Uuid, usize);

fn references(text: &str, hosts: &HashSet<String>) -> Vec<Reference> {
    let plain = links::masked(text);
    let mut found: Vec<Reference> = links::targets(&plain, hosts).into_iter().map(|(id, at)| (Kind::Document, id, at)).collect();
    for (kind, rule) in [(Kind::Image, &covers::REFERENCE), (Kind::Video, &links::VIDEO)] {
        found.extend(rule.captures_iter(&plain).filter_map(|one| Some((kind, Uuid::parse_str(&one[1]).ok()?, one.get(0)?.start()))));
    }
    found.sort_by_key(|one| one.2);
    found
}

/// 連結的文字或圖片的說明；不是 Markdown 連結時就是網址本身。
fn link_text(text: &str, at: usize) -> String {
    static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"!?\[([^\]\n]*)\]\(\s*<?([^)\s>]*)").expect("固定的規則"));
    let start = text[..at].rfind('\n').map_or(0, |found| found + 1);
    let end = text[at..].find('\n').map_or(text.len(), |found| at + found);
    for link in LINK.captures_iter(&text[start..end]) {
        let (Some(label), Some(address)) = (link.get(1), link.get(2)) else { continue };
        if (address.start()..=address.end()).contains(&(at - start)) {
            let label = label.as_str().trim();
            return if label.is_empty() { address.as_str() } else { label }.to_string();
        }
    }
    let rest = &text[at..];
    match rest.find(|c: char| is_space(c) || ")>]".contains(c)) {
        Some(end) => rest[..end].to_string(),
        None => rest.chars().take(80).collect(),
    }
}

fn line_of(text: &str, at: usize) -> usize {
    text[..at].matches('\n').count() + 1
}

struct Page {
    id: Uuid,
    title: String,
    category: Option<Uuid>,
    category_name: Option<String>,
    version_id: Uuid,
    version: i32,
    body: String,
    references: Vec<Reference>,
    issues: Vec<Value>,
}

fn issue(kind: &str, severity: &str, reason: String, target: Uuid, text: String, line: Option<usize>, more: Value) -> Value {
    let mut issue = json!({ "kind": kind, "severity": severity, "reason": reason, "target": target, "text": text, "line": line });
    if let (Some(issue), Value::Object(more)) = (issue.as_object_mut(), more) {
        issue.extend(more);
    }
    issue
}

/// 目前版本是 Markdown、不在回收桶裡的文件，連同內容。
async fn pages(app: &App) -> Result<Vec<Page>, Error> {
    type Row = (Uuid, String, Option<Uuid>, Option<String>, Uuid, i32, String);
    let sql = format!(
        "SELECT d.id, d.title, d.category_id, c.name, v.id, v.number, v.path FROM documents_document d
         JOIN documents_version v ON v.id = d.current_version_id LEFT JOIN documents_category c ON c.id = d.category_id
         WHERE NOT d.is_trashed AND d.format = 'md' AND {VISIBLE} ORDER BY d.title, d.id"
    );
    let rows: Vec<Row> = sqlx::query_as(AssertSqlSafe(sql)).fetch_all(&app.pool).await?;
    let (root, hosts) = (app.config.documents.clone(), app.config.host_names());
    files::work(move || {
        rows.into_iter()
            .map(|(id, title, category, category_name, version_id, version, path)| {
                let content = files::read_version(&root, id, version_id, &path)?;
                let body = String::from_utf8_lossy(content.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&content)).into_owned();
                let references = references(&body, &hosts);
                Ok(Page { id, title, category, category_name, version_id, version, body, references, issues: Vec::new() })
            })
            .collect()
    })
    .await
}

fn wanted(pages: &[Page], kind: Kind) -> Vec<Uuid> {
    pages.iter().flat_map(|page| &page.references).filter(|one| one.0 == kind).map(|one| one.1).collect()
}

/// 在主機上執行時沒有 `user`，可以看到全部。只有管理員能知道連結本的標題；對其他人來說那個連結就是打不開。
pub async fn scan(app: &App, user: Option<&User>) -> Result<Value, Error> {
    let pool = &app.pool;
    let allowed = match user {
        Some(user) => documents::allowed_to(pool, user).await?,
        None => "TRUE",
    };
    let mut pages = pages(app).await?;
    let sql = format!("SELECT d.id, d.title, d.is_trashed FROM documents_document d WHERE d.id = ANY($1) AND {allowed}");
    let linked: Vec<(Uuid, String, bool)> = sqlx::query_as(AssertSqlSafe(sql)).bind(wanted(&pages, Kind::Document)).fetch_all(pool).await?;
    let linked: HashMap<Uuid, (String, bool)> = linked.into_iter().map(|(id, title, trashed)| (id, (title, trashed))).collect();
    let mut media: HashMap<Uuid, (Uuid, String, bool)> = HashMap::new();
    for (kind, table) in [(Kind::Image, "documents_documentimage"), (Kind::Video, "documents_documentvideo")] {
        let sql = format!(
            "SELECT m.id, d.id, d.title, d.is_trashed FROM {table} m JOIN documents_document d ON d.id = m.document_id WHERE m.id = ANY($1)"
        );
        let rows: Vec<(Uuid, Uuid, String, bool)> = sqlx::query_as(AssertSqlSafe(sql)).bind(wanted(&pages, kind)).fetch_all(pool).await?;
        media.extend(rows.into_iter().map(|(id, owner, title, trashed)| (id, (owner, title, trashed))));
    }
    for page in &mut pages {
        for &(kind, target, at) in &page.references {
            let found = match kind {
                Kind::Document if target == page.id => None,
                Kind::Document => match linked.get(&target) {
                    None => Some(("broken", "文件不存在（已永久刪除，或網址打錯）".to_string(), Value::Null)),
                    Some((title, true)) => Some(("broken", format!("「{title}」已移入回收桶"), json!({ "target_title": title }))),
                    Some(_) => None,
                },
                _ => match media.get(&target) {
                    None => Some(("broken", format!("{}不存在（未使用超過 24 小時已清除，或網址打錯）", kind.label()), Value::Null)),
                    Some((owner, ..)) if *owner == page.id => None,
                    Some((owner, title, trashed)) => {
                        let owner = json!({ "owner": { "id": owner, "title": title } });
                        Some(if *trashed {
                            ("broken", format!("{}屬於已移入回收桶的「{title}」", kind.label()), owner)
                        } else {
                            let label = kind.label();
                            ("warning", format!("{label}屬於另一份文件「{title}」：那份文件移入回收桶後就會失效，訪客也看不到"), owner)
                        })
                    }
                },
            };
            if let Some((severity, reason, more)) = found {
                let (text, line) = (link_text(&page.body, at), line_of(&page.body, at));
                page.issues.push(issue(kind.name(), severity, reason, target, text, Some(line), more));
            }
        }
    }
    unpublished(app, &mut pages, allowed).await?;

    let checked = pages.len();
    pages.retain(|page| !page.issues.is_empty());
    pages.sort_by(|a, b| (&a.title, a.id).cmp(&(&b.title, b.id)));
    let count = |severity: &str| pages.iter().flat_map(|page| &page.issues).filter(|issue| issue["severity"] == severity).count();
    let summary = json!({ "documents": pages.len(), "broken": count("broken"), "warnings": count("warning"), "checked": checked });
    let rows: Vec<Value> = pages
        .into_iter()
        .map(|mut page| {
            page.issues.sort_by_key(|issue| (issue["line"].is_null(), issue["line"].as_u64()));
            json!({
                "id": page.id, "title": page.title, "category": page.category, "category_name": page.category_name,
                "version": page.version, "issues": page.issues,
            })
        })
        .collect();
    Ok(json!({ "summary": summary, "documents": rows, "storage": kept_media(pool).await? }))
}

/// 公開文章連到沒有公開的文件時，訪客只看得到文字。
async fn unpublished(app: &App, pages: &mut [Page], allowed: &str) -> sqlx::Result<()> {
    let ids: Vec<Uuid> = pages.iter().map(|page| page.id).collect();
    let articles: Vec<(Uuid, Uuid, i32, String)> = sqlx::query_as(
        "SELECT p.document_id, p.version_id, v.number, p.body FROM documents_articlepublication p
         JOIN documents_version v ON v.id = p.version_id WHERE p.document_id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(&app.pool)
    .await?;
    let sql = format!(
        "SELECT p.document_id, d.id, d.title FROM documents_articlepublication p JOIN documents_versionlink l ON l.version_id = p.version_id
         JOIN documents_document d ON d.id = l.target_id
         WHERE NOT d.is_trashed AND d.id <> p.document_id AND {allowed}
            AND NOT EXISTS (SELECT 1 FROM documents_articlepublication o WHERE o.document_id = d.id)"
    );
    let mut hidden: HashMap<Uuid, HashMap<Uuid, String>> = HashMap::new();
    for (from, to, title) in sqlx::query_as::<_, (Uuid, Uuid, String)>(AssertSqlSafe(sql)).fetch_all(&app.pool).await? {
        hidden.entry(from).or_default().insert(to, title);
    }
    let hosts = app.config.host_names();
    for (document, version, number, body) in articles {
        let (Some(titles), Some(page)) = (hidden.get(&document), pages.iter_mut().find(|page| page.id == document)) else { continue };
        for (kind, target, at) in references(&body, &hosts) {
            let Some(title) = titles.get(&target).filter(|_| kind == Kind::Document) else { continue };
            // 公開的就是正在編輯的版本時，行號才有用。
            let line = (version == page.version_id).then(|| line_of(&body, at));
            let more = json!({ "published_version": number, "target_title": title });
            let reason = format!("公開文章連到未公開的「{title}」：訪客只會看到文字");
            page.issues.push(issue("public", "warning", reason, target, link_text(&body, at), line, more));
        }
    }
    Ok(())
}

/// 目前版本沒有使用的圖片和影片：舊版本還留著的，和完全沒有使用的（24 小時後清掉）。
async fn kept_media(pool: &PgPool) -> sqlx::Result<Value> {
    let (mut old, mut counts, mut unused_bytes) = (Vec::new(), Map::new(), 0);
    for (kind, name, table, through, field, besides) in [
        ("image", "images", "documents_documentimage", "documents_versionimage", "image_id", {
            "AND NOT EXISTS (SELECT 1 FROM mistakes_mistakeitem q WHERE q.image_id = m.id)"
        }),
        ("video", "videos", "documents_documentvideo", "documents_versionvideo", "video_id", ""),
    ] {
        let from = format!("FROM {table} m JOIN documents_document d ON d.id = m.document_id WHERE NOT d.is_trashed");
        let used = format!("EXISTS (SELECT 1 FROM {through} u WHERE u.{field} = m.id)");
        let sql = format!(
            "SELECT m.id, m.size, d.id, d.title,
                ARRAY(SELECT v.number FROM {through} u JOIN documents_version v ON v.id = u.version_id WHERE u.{field} = m.id ORDER BY 1)
             {from} AND {used} AND NOT EXISTS (SELECT 1 FROM {through} u WHERE u.{field} = m.id AND u.version_id = d.current_version_id)
             ORDER BY d.title, m.id"
        );
        let rows: Vec<(Uuid, i64, Uuid, String, Vec<i32>)> = sqlx::query_as(AssertSqlSafe(sql)).fetch_all(pool).await?;
        old.extend(rows.into_iter().map(|(id, size, document, title, versions)| {
            (size, json!({ "kind": kind, "id": id, "size": size, "versions": versions, "document": { "id": document, "title": title } }))
        }));
        let sql = format!("SELECT count(*), coalesce(sum(m.size), 0)::bigint {from} AND NOT {used} {besides}");
        let (count, bytes): (i64, i64) = sqlx::query_as(AssertSqlSafe(sql)).fetch_one(pool).await?;
        counts.insert(name.into(), json!(count));
        unused_bytes += bytes;
    }
    counts.insert("bytes".into(), json!(unused_bytes));
    let bytes: i64 = old.iter().map(|one| one.0).sum();
    let old: Vec<Value> = old.into_iter().map(|one| one.1).collect();
    Ok(json!({ "old_versions": old, "old_versions_bytes": bytes, "unused": counts }))
}

pub async fn broken_links(State(app): State<App>, visit: Visit) -> Answer {
    let user = visit.member()?;
    documents::require_editor(&user)?;
    web::ok(scan(&app, Some(&user)).await?)
}
