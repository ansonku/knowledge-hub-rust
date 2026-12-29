//! 管理員審核留言、復原，以及留言的設定。對應 comments/admin_api.py 與 review.py。
//! 每次操作改到的資料都用同一個時間，之後又有變動就看得出來；復原只還原沒有再變動的部分。

use std::collections::BTreeSet;

use axum::extract::{Request, State};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use sqlx::{AssertSqlSafe, FromRow, PgConnection, Row};
use uuid::Uuid;

use crate::{
    App, activity, comment_rules as rules,
    comments::{self, Author, COMMENT, Comment, Reader, Settings, Touched, Whose},
    django, documents,
    input::{Input, Text},
    notices::{self, Described},
    site::Site,
    text::is_space,
    users::{User, audit},
    visit::Visit,
    web::{self, Answer, Error, Id},
};

const PAGE_SIZE: i64 = 50;
const MAX_ACTION: usize = 200;
const EXCERPT: usize = 60;
const MAX_WORDS: usize = 200;
const MAX_WORD: usize = 50;
const ACTIONS: [&str; 6] = ["approve", "approve_trust", "delete", "delete_block", "untrust", "unblock"];
const BAD_IDS: &str = "選取的項目不正確，請重新整理。";

// ---- 列表 ----------------------------------------------------------------------------------

/// 回收桶裡的文件的留言，等文件回來才看得到。
const LISTED: &str =
    " c.deleted_at IS NULL AND EXISTS (SELECT 1 FROM documents_document d WHERE d.id = c.document_id AND NOT d.is_trashed) ";

async fn counts(app: &App) -> sqlx::Result<Value> {
    let sql = format!(
        "SELECT (SELECT count(*) FROM comments_comment c WHERE c.status = 'pending' AND {LISTED}),
                (SELECT count(*) FROM comments_comment c WHERE c.status = 'approved' AND {LISTED}),
                (SELECT count(*) FROM comments_visitor WHERE trusted_at IS NOT NULL),
                (SELECT count(*) FROM comments_visitor WHERE blocked_at IS NOT NULL)"
    );
    let (pending, approved, trusted, blocked): (i64, i64, i64, i64) = sqlx::query_as(AssertSqlSafe(sql)).fetch_one(&app.pool).await?;
    Ok(json!({ "pending": pending, "approved": approved, "trusted": trusted, "blocked": blocked }))
}

fn excerpt(text: &str) -> String {
    let line = comments::one_line(text);
    match line.char_indices().nth(EXCERPT) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}

async fn comment_rows(app: &App, settings: &Settings, tab: &str, page: i64) -> Result<(Vec<Value>, bool), Error> {
    let mut db = app.pool.acquire().await?;
    let sql = format!("{COMMENT} WHERE c.status = $1 AND {LISTED} ORDER BY c.created_at DESC, c.id DESC LIMIT $2 OFFSET $3");
    let mut rows: Vec<Comment> =
        sqlx::query_as(AssertSqlSafe(sql)).bind(tab).bind(PAGE_SIZE + 1).bind((page - 1) * PAGE_SIZE).fetch_all(&mut *db).await?;
    let more = rows.len() as i64 > PAGE_SIZE;
    rows.truncate(PAGE_SIZE as usize);
    let targets =
        comments::by_ids(&mut db, &rows.iter().flat_map(|row| [row.reply_to_id, row.parent_id]).flatten().collect::<Vec<_>>()).await?;
    let documents: Vec<(Uuid, String, bool, bool)> = sqlx::query_as(
        "SELECT d.id, d.title, d.presentation = 'gallery', EXISTS (SELECT 1 FROM documents_articlepublication p WHERE p.document_id = d.id)
         FROM documents_document d WHERE d.id = ANY($1)",
    )
    .bind(rows.iter().map(|row| row.document_id).collect::<Vec<_>>())
    .fetch_all(&mut *db)
    .await?;
    let site_name = Site::current(&app.pool).await?.name;
    let show = |row: &Comment| {
        let (name, badge) = row.author(settings, &site_name);
        let target = row.reply_to_id.or(if row.reply_to_deleted { None } else { row.parent_id }).and_then(|id| targets.get(&id));
        let answers = row.parent_id.map(|_| match target.filter(|target| target.deleted_at.is_none()) {
            Some(target) => json!({ "name": target.author(settings, &site_name).0, "text": excerpt(&target.text) }),
            None => json!({ "name": null, "text": null }),
        });
        let member = row.user_id.map(|id| {
            let shown = row.display_name.as_ref().filter(|name| !name.is_empty()).or(row.username.as_ref());
            json!({ "id": id, "name": shown })
        });
        let document = documents.iter().find(|document| document.0 == row.document_id);
        json!({
            "id": row.id, "name": name, "badge": badge, "color": row.color(), "text": row.text, "has_link": row.has_link,
            "created_at": web::time(row.created_at), "pending": row.is_pending(), "reply_to": answers, "member": member,
            "visitor": row.visitor_id.map(|id| json!({ "id": id, "trusted": row.trusted, "blocked": row.blocked })),
            "document": document.map(|(id, title, album, published)| json!({ "id": id, "title": title, "album": album, "published": published })),
        })
    };
    Ok((rows.iter().map(show).collect(), more))
}

#[derive(FromRow)]
struct VisitorRow {
    id: i64,
    name: String,
    token_hash: String,
    since: Option<DateTime<Utc>>,
    last_seen_at: DateTime<Utc>,
    comments: i64,
}

async fn visitor_rows(app: &App, tab: &str, page: i64) -> Result<(Vec<Value>, bool), Error> {
    let field = if tab == "trusted" { "trusted_at" } else { "blocked_at" };
    let sql = format!(
        "SELECT v.id, v.name, v.token_hash, coalesce(v.trusted_at, v.blocked_at) AS since, v.last_seen_at,
            (SELECT count(*) FROM comments_comment c WHERE c.visitor_id = v.id AND c.status = 'approved' AND c.deleted_at IS NULL) AS comments
         FROM comments_visitor v WHERE v.{field} IS NOT NULL ORDER BY v.{field} DESC, v.id DESC LIMIT $1 OFFSET $2"
    );
    let mut rows: Vec<VisitorRow> =
        sqlx::query_as(AssertSqlSafe(sql)).bind(PAGE_SIZE + 1).bind((page - 1) * PAGE_SIZE).fetch_all(&app.pool).await?;
    let more = rows.len() as i64 > PAGE_SIZE;
    rows.truncate(PAGE_SIZE as usize);
    let show = |row: &VisitorRow| {
        json!({
            "id": row.id, "name": row.name, "color": comments::color(Some(&row.token_hash)), "comments": row.comments,
            "since": row.since.map(web::time), "last_seen_at": web::time(row.last_seen_at),
        })
    };
    Ok((rows.iter().map(show).collect(), more))
}

pub async fn list(State(app): State<App>, visit: Visit) -> Answer {
    let query = Input::query(&visit.query());
    let mut fields = query.fields();
    let tab = fields.choice("tab", &["pending", "approved", "trusted", "blocked"], false, false).unwrap_or_else(|| "pending".into());
    let page = fields.number("page", Some((1, 1000)), true).unwrap_or(1);
    fields.done()?;
    let settings = Settings::current(&mut *app.pool.acquire().await?).await?;
    let (results, more) = match tab.as_str() {
        "pending" | "approved" => comment_rows(&app, &settings, &tab, page).await?,
        _ => visitor_rows(&app, &tab, page).await?,
    };
    // 最近 24 小時自動擋下的；以小時計數，所以是大約的。
    let turned_away: i64 =
        sqlx::query_scalar("SELECT coalesce(sum(count), 0)::bigint FROM comments_blockedcount WHERE hour > now() - interval '24 hours'")
            .fetch_one(&app.pool)
            .await?;
    web::ok(json!({
        "tab": tab, "page": page, "more": more, "results": results, "counts": counts(&app).await?, "turned_away": turned_away,
        "enabled": settings.enabled, "review": settings.review,
    }))
}

pub async fn summary(State(app): State<App>) -> Answer {
    web::ok(json!({ "pending": counts(&app).await?["pending"] }))
}

// ---- 操作與復原 ------------------------------------------------------------------------------

/// 訪客在操作之前的樣子。
#[derive(FromRow, Clone)]
pub struct Before {
    id: i64,
    trusted_at: Option<DateTime<Utc>>,
    blocked_at: Option<DateTime<Utc>>,
}

/// 可以復原的一次操作，留在記憶體 10 分鐘。
#[derive(Clone)]
pub struct Done {
    action: String,
    at: DateTime<Utc>,
    comments: Vec<Uuid>,
    visitors: Vec<Before>,
}

/// 一律先鎖留言再鎖訪客，順序固定。
async fn lock_visitors(db: &mut PgConnection, ids: &[i64]) -> sqlx::Result<Vec<Before>> {
    sqlx::query_as("SELECT id, trusted_at, blocked_at FROM comments_visitor WHERE id = ANY($1) ORDER BY id FOR UPDATE")
        .bind(ids)
        .fetch_all(db)
        .await
}

/// 整批記一筆：只有數量和文件，不記內容和是誰寫的。
async fn record(
    db: &mut PgConnection,
    name: &str,
    actor: Uuid,
    touched: &[Touched],
    visitors: usize,
    undone: Option<&str>,
) -> sqlx::Result<()> {
    let titles: Vec<String> = sqlx::query_scalar("SELECT title FROM documents_document WHERE id = ANY($1) ORDER BY title, id")
        .bind(touched.iter().map(|comment| comment.document_id).collect::<Vec<_>>())
        .fetch_all(&mut *db)
        .await?;
    let shown = &titles[..titles.len().min(5)];
    let mut detail = json!({ "count": touched.len(), "visitors": visitors, "documents": shown, "document_count": titles.len() });
    if let Some(action) = undone {
        detail["action"] = json!(action);
    }
    audit(db, &format!("comments_{name}"), actor, Some(actor), json!({ "comments": detail })).await
}

enum Chosen {
    Comments(Vec<Uuid>),
    Visitors(Vec<i64>),
}

struct Outcome {
    changed: usize,
    skipped: usize,
    visitors: usize,
    undo: Option<(String, Done)>,
}

/// 只有還在等審核的才處理時，先挑出來再用 `act`。
async fn waiting(db: &mut PgConnection, id: Uuid) -> sqlx::Result<Vec<Uuid>> {
    sqlx::query_scalar("SELECT id FROM comments_comment WHERE id = $1 AND status = 'pending' AND deleted_at IS NULL")
        .bind(id)
        .fetch_all(db)
        .await
}

async fn act(db: &mut PgConnection, action: &str, chosen: &Chosen, actor: Uuid) -> Result<Outcome, Error> {
    let now = notices::now();
    let mut action = action;
    if action == "approve_trust" && Settings::current(db).await?.review != "first" {
        action = "approve"; // 其他設定下信任沒有作用，不能默默留著
    }
    let (touched, changed, wanted) = match chosen {
        Chosen::Comments(ids) => {
            let touched: Vec<Touched> = if action.starts_with("approve") {
                comments::lock_threads(db, ids).await?;
                sqlx::query_as(
                    "UPDATE comments_comment SET status = 'approved', approved_at = $2, approved_by_id = $3
                     WHERE id = ANY($1) AND deleted_at IS NULL AND status = 'pending' RETURNING id, document_id, visitor_id",
                )
                .bind(ids)
                .bind(now)
                .bind(actor)
                .fetch_all(&mut *db)
                .await?
            } else {
                comments::delete(db, ids, Some(actor), Whose::Anyone, now).await?
            };
            let writers: Vec<i64> = touched.iter().filter_map(|comment| comment.visitor_id).collect::<BTreeSet<_>>().into_iter().collect();
            let mut changed = match action {
                "approve_trust" | "delete_block" => lock_visitors(db, &writers).await?,
                _ => Vec::new(),
            };
            changed.retain(|visitor| visitor.blocked_at.is_none() && (action == "delete_block" || visitor.trusted_at.is_none()));
            (touched, changed, ids.len())
        }
        Chosen::Visitors(ids) => {
            let mut changed = lock_visitors(db, ids).await?;
            changed.retain(|visitor| if action == "untrust" { visitor.trusted_at.is_some() } else { visitor.blocked_at.is_some() });
            (Vec::new(), changed, ids.len())
        }
    };
    let set = match action {
        "approve_trust" => "trusted_at = $2",
        "delete_block" => "blocked_at = $2, trusted_at = NULL",
        "untrust" => "trusted_at = CASE WHEN $2::timestamptz IS NULL THEN trusted_at END",
        _ => "blocked_at = CASE WHEN $2::timestamptz IS NULL THEN blocked_at END",
    };
    if !changed.is_empty() {
        sqlx::query(AssertSqlSafe(format!("UPDATE comments_visitor SET {set} WHERE id = ANY($1)")))
            .bind(changed.iter().map(|visitor| visitor.id).collect::<Vec<_>>())
            .bind(now)
            .execute(&mut *db)
            .await?;
    }
    let done = if matches!(chosen, Chosen::Comments(_)) { touched.len() } else { changed.len() };
    let visitors = changed.len();
    let mut undo = None;
    if done > 0 {
        record(db, action, actor, &touched, visitors, None).await?;
        let comments = touched.iter().map(|comment| comment.id).collect();
        let code = URL_SAFE_NO_PAD.encode(django::random_bytes::<16>());
        undo = Some((code, Done { action: action.into(), at: now, comments, visitors: changed }));
    }
    Ok(Outcome { changed: done, skipped: wanted - done, visitors, undo })
}

/// 去掉重複的，順序不變。
fn unique<T: PartialEq>(items: Vec<T>) -> Vec<T> {
    items.into_iter().fold(Vec::new(), |mut kept, item| {
        if !kept.contains(&item) {
            kept.push(item);
        }
        kept
    })
}

pub async fn actions(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let action = fields.choice("action", &ACTIONS, true, false);
    let ids = fields.values("ids", MAX_ACTION);
    let (Some(action), Some(ids)) = (action, ids) else {
        fields.done()?;
        return Err(Error::Broken("欄位檢查沒有結果"));
    };
    let bad = || Error::Invalid(json!({ "ids": [BAD_IDS] }));
    let chosen = if matches!(action.as_str(), "untrust" | "unblock") {
        let ids: Option<Vec<i64>> = ids.iter().map(|id| crate::input::number_of(id).filter(|&id| id >= 1)).collect();
        Chosen::Visitors(unique(ids.ok_or_else(bad)?))
    } else {
        let ids: Option<Vec<Uuid>> = ids.iter().map(crate::input::id_of).collect();
        Chosen::Comments(unique(ids.ok_or_else(bad)?))
    };
    let mut db = app.pool.begin().await?;
    let done = act(&mut db, &action, &chosen, user.id).await?;
    db.commit().await?;
    let code = done.undo.as_ref().map(|(code, _)| code.clone());
    if let Some((code, action)) = done.undo {
        app.limits.comments.undo.put((user.id, code), action);
    }
    web::ok(json!({
        "changed": done.changed, "skipped": done.skipped, "visitors": done.visitors, "undo": code, "counts": counts(&app).await?,
    }))
}

pub async fn undo(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let code = fields.text("undo", Text { most: 64, ..Text::required() });
    fields.done()?;
    // 拿走的人才能復原，按兩次只會復原一次。
    let key = (user.id, code.unwrap_or_default());
    let done = app.limits.comments.undo.take(&key).ok_or_else(|| Error::Invalid(json!({ "detail": "已經不能復原了。" })))?;
    let result = async {
        let mut db = app.pool.begin().await?;
        let result = take_back(&mut db, &done, user.id).await?;
        db.commit().await?;
        Ok::<_, sqlx::Error>(result)
    }
    .await;
    let (changed, skipped) = match result {
        Ok(result) => result,
        Err(error) => {
            app.limits.comments.undo.put(key, done);
            return Err(error.into());
        }
    };
    web::ok(json!({ "changed": changed, "skipped": skipped, "counts": counts(&app).await? }))
}

async fn take_back(db: &mut PgConnection, done: &Done, actor: Uuid) -> sqlx::Result<(usize, usize)> {
    let mut touched: Vec<Touched> = Vec::new();
    if !done.comments.is_empty() {
        comments::lock_threads(db, &done.comments).await?;
        let sql = if done.action.starts_with("approve") {
            // 有人回覆了就不能再藏起來。
            "UPDATE comments_comment c SET status = 'pending', approved_at = NULL, approved_by_id = NULL
             WHERE id = ANY($1) AND status = 'approved' AND approved_at = $2 AND deleted_at IS NULL AND NOT EXISTS (
                SELECT 1 FROM comments_comment r WHERE r.deleted_at IS NULL AND (r.parent_id = c.id OR r.reply_to_id = c.id))
             RETURNING id, document_id, visitor_id"
        } else {
            "UPDATE comments_comment SET deleted_at = NULL, deleted_by_id = NULL WHERE id = ANY($1) AND deleted_at = $2
             RETURNING id, document_id, visitor_id"
        };
        touched = sqlx::query_as(sql).bind(&done.comments).bind(done.at).fetch_all(&mut *db).await?;
    }
    let now = lock_visitors(db, &done.visitors.iter().map(|visitor| visitor.id).collect::<Vec<_>>()).await?;
    let mut visitors = 0;
    for before in &done.visitors {
        let Some(visitor) = now.iter().find(|visitor| visitor.id == before.id) else { continue };
        let is_same = match done.action.as_str() {
            "approve_trust" => visitor.trusted_at == Some(done.at),
            "delete_block" => visitor.blocked_at == Some(done.at),
            _ => visitor.trusted_at.is_none() && visitor.blocked_at.is_none(),
        };
        if is_same {
            sqlx::query("UPDATE comments_visitor SET trusted_at = $2, blocked_at = $3 WHERE id = $1")
                .bind(before.id)
                .bind(before.trusted_at)
                .bind(before.blocked_at)
                .execute(&mut *db)
                .await?;
            visitors += 1;
        }
    }
    let is_about_visitors = matches!(done.action.as_str(), "untrust" | "unblock");
    let (changed, wanted) = if is_about_visitors { (visitors, done.visitors.len()) } else { (touched.len(), done.comments.len()) };
    if changed > 0 || visitors > 0 {
        record(db, "undone", actor, &touched, visitors, Some(&done.action)).await?;
    }
    Ok((changed, wanted - changed))
}

/// 回覆一則留言；還在等審核的會一起核准，兩件事都成功或都不做。
pub async fn reply(State(app): State<App>, visit: Visit, Id(id): Id, request: Request) -> Answer {
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let text = fields.text("text", Text { most: 5000, required: true, blank: true, trim: false });
    let trust = fields.flag("trust", false).unwrap_or(false);
    fields.done()?;
    let mut db = app.pool.begin().await?;
    let found = sqlx::query("SELECT document_id, status FROM comments_comment WHERE id = $1 AND deleted_at IS NULL")
        .bind(id)
        .fetch_optional(&mut *db)
        .await?
        .ok_or_else(|| Error::Invalid(json!({ "detail": "這則留言已經被刪除了，請重新整理。" })))?;
    let (document, status): (Uuid, String) = (found.try_get(0)?, found.try_get(1)?);
    let mut approved = false;
    if status == "pending" {
        let action = if trust { "approve_trust" } else { "approve" };
        approved = act(&mut db, action, &Chosen::Comments(vec![id]), user.id).await?.changed > 0;
    }
    let taken = comments::check_member_rate(&app, user.id)?;
    let added = comments::add(&mut db, document, &text.unwrap_or_default(), Author::Member(user.id), Some(id), notices::now()).await;
    let added = match added {
        Ok(added) => added,
        Err(error) => {
            app.limits.comments.members.give_back(&user.id.to_string(), taken);
            return Err(error.into());
        }
    };
    db.commit().await?;
    comments::created(&app, &Reader::of(&app, &visit).await?, added, Some(approved)).await
}

// ---- 設定 ----------------------------------------------------------------------------------

async fn payload(app: &App, user: &User) -> Answer {
    let mut db = app.pool.acquire().await?;
    let settings = Settings::current(&mut db).await?;
    let site_name = Site::current(&app.pool).await?.name;
    let signed = |choice| comments::shown_member(user.role, &user.display_name, choice, &site_name).0;
    let linked: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM messaging_telegramlink WHERE user_id = $1)")
        .bind(user.id)
        .fetch_one(&mut *db)
        .await?;
    web::ok(json!({
        "enabled": settings.enabled, "review": settings.review, "admin_name": settings.admin_name, "blocked_words": settings.blocked_words,
        "per_10_minutes": settings.per_10_minutes, "per_day": settings.per_day, "pending_limit": settings.pending_limit,
        "names": { "name": signed("name"), "site": signed("site") },
        "telegram_notify": notices::enabled(&mut db, notices::COMMENT).await?, "telegram_linked": linked,
        "updated_at": settings.updated_at.map(web::time),
    }))
}

pub async fn settings(State(app): State<App>, visit: Visit) -> Answer {
    payload(&app, &*visit.member()?).await
}

/// 每行一個，去掉空白行和重複的。
fn tidy_words(value: &str) -> Result<String, String> {
    let mut words: Vec<(String, &str)> = Vec::new();
    for line in rules::lines(value) {
        let folded = rules::fold(line).trim_matches(is_space).to_string();
        if !folded.is_empty() && !words.iter().any(|(known, _)| *known == folded) {
            words.push((folded, line.trim_matches(is_space)));
        }
    }
    if words.len() > MAX_WORDS {
        return Err(format!("封鎖詞最多 {MAX_WORDS} 個。"));
    }
    if words.iter().any(|(_, word)| word.chars().count() > MAX_WORD) {
        return Err(format!("每個封鎖詞最多 {MAX_WORD} 個字。"));
    }
    Ok(words.into_iter().map(|(_, word)| word).collect::<Vec<_>>().join("\n"))
}

/// 只改有送來的欄位。
pub async fn update_settings(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let enabled = fields.flag("enabled", false);
    let review = fields.choice("review", &["first", "every", "none"], false, false);
    let admin_name = fields.choice("admin_name", &["name", "site"], false, false);
    let mut words = fields.text("blocked_words", Text { most: MAX_WORDS * (MAX_WORD + 2), required: false, blank: true, trim: true });
    if let Some(given) = &words {
        match tidy_words(given) {
            Ok(tidied) => words = Some(tidied),
            Err(problem) => fields.fail("blocked_words", &[&problem]),
        }
    }
    let mut number = |name: &str, range| if fields.has(name) { fields.number(name, Some(range), false) } else { None };
    let numbers = [
        ("per_10_minutes", number("per_10_minutes", (1, 100))),
        ("per_day", number("per_day", (1, 1000))),
        ("pending_limit", number("pending_limit", (10, 5000))),
    ];
    fields.done()?;
    let mut fields = input.fields();
    let notify = fields.flag("telegram_notify", false);
    fields.done()?;

    let mut db = app.pool.begin().await?;
    Settings::create(&mut db).await?;
    let old: Settings = sqlx::query_as("SELECT * FROM comments_commentsettings WHERE id = 1 FOR UPDATE").fetch_one(&mut *db).await?;
    let mut changes = Map::new();
    let mut change = |name: &str, from: Value, to: Option<Value>| {
        if let Some(to) = to.filter(|to| *to != from) {
            changes.insert(name.into(), json!({ "from": from, "to": to }));
        }
    };
    change("enabled", json!(old.enabled), enabled.map(Value::from));
    change("review", json!(old.review), review.clone().map(Value::from));
    change("admin_name", json!(old.admin_name), admin_name.clone().map(Value::from));
    for ((name, new), old) in numbers.into_iter().zip([old.per_10_minutes, old.per_day, old.pending_limit]) {
        change(name, json!(old), new.map(Value::from));
    }
    if let Some(words) = words.as_ref().filter(|words| **words != old.blocked_words) {
        // 稽核只記有幾個，不記是哪些字。
        let count = |text: &str| rules::lines(text).len();
        changes.insert("blocked_words".into(), json!({ "from": count(&old.blocked_words), "to": count(words) }));
    }
    if !changes.is_empty() {
        sqlx::query(
            "UPDATE comments_commentsettings SET enabled = coalesce($1, enabled), review = coalesce($2, review),
                admin_name = coalesce($3, admin_name), blocked_words = coalesce($4, blocked_words),
                per_10_minutes = coalesce($5, per_10_minutes)::smallint, per_day = coalesce($6, per_day)::smallint,
                pending_limit = coalesce($7, pending_limit)::smallint, updated_at = clock_timestamp(), updated_by_id = $8 WHERE id = 1",
        )
        .bind(enabled)
        .bind(review)
        .bind(admin_name)
        .bind(words)
        .bind(numbers[0].1)
        .bind(numbers[1].1)
        .bind(numbers[2].1)
        .bind(user.id)
        .execute(&mut *db)
        .await?;
        audit(&mut db, "comment_settings_updated", user.id, Some(user.id), json!({ "comment_settings": changes })).await?;
    }
    if let Some(wanted) = notify
        && wanted != notices::enabled(&mut db, notices::COMMENT).await?
    {
        notices::switch(&mut db, user.id, &[(notices::COMMENT.into(), wanted)], None).await?;
    }
    db.commit().await?;
    payload(&app, &user).await
}

/// 一篇文章收不收新留言。馬上生效，不算更新文件。
pub async fn document_switch(State(app): State<App>, visit: Visit, Id(id): Id, request: Request) -> Answer {
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let value = fields.flag("comments_enabled", true);
    fields.done()?;
    let value = value.unwrap_or_default();
    let mut db = app.pool.begin().await?;
    documents::lock(&mut db, documents::VISIBLE, id).await?;
    let before: bool =
        sqlx::query_scalar("SELECT comments_enabled FROM documents_document WHERE id = $1").bind(id).fetch_one(&mut *db).await?;
    if before != value {
        let detail = json!({ "comments_enabled": { "from": before, "to": value } });
        activity::record(&mut db, id, user.id, "metadata", None, detail).await?;
        sqlx::query("UPDATE documents_document SET comments_enabled = $2 WHERE id = $1").bind(id).bind(value).execute(&mut *db).await?;
    }
    db.commit().await?;
    let site = Settings::current(&mut *app.pool.acquire().await?).await?.enabled;
    web::ok(json!({ "comments_enabled": value, "comments_site_enabled": site }))
}

// ---- Telegram 訊息下面的按鈕 -------------------------------------------------------------------

/// 按下按鈕的結果。
#[derive(Default)]
pub struct Pressed {
    /// 按鈕旁顯示的一句話。
    pub answer: String,
    /// 訊息的新內容（HTML）；None 就不改。
    pub edited: Option<String>,
    pub markup: Option<Value>,
}

const HANDLED: &str = "這則已經處理過了。";

fn state_of(comment: &Option<Described>) -> &'static str {
    match comment {
        Some(comment) if !comment.is_deleted && comment.is_pending => "這則留言還在等待審核。",
        Some(comment) if !comment.is_deleted => HANDLED,
        _ => "這則留言已經刪除。",
    }
}

/// 同一則訊息，最上面寫處理的結果。`shown` 是 Telegram 上目前的內容，留言已經不在時使用。
fn outcome(comment: &Option<Described>, line: &str, shown: &str) -> Option<String> {
    Some(match comment {
        Some(comment) => comment.message(line).html(),
        None => format!("<b>{}</b>\n{}", notices::escape(line), notices::escape(shown)).trim().to_string(),
    })
}

/// 每次按下都重新確認身分和留言的狀態，因為網站上可能已經處理過了。
pub async fn press(app: &App, user: &User, data: &str, shown: &str) -> Result<Pressed, Error> {
    if !user.acts_as_admin(&app.pool).await? {
        return Ok(Pressed {
            answer: "管理員需要先開啟雙因素驗證，才能使用管理功能。".into(), ..Pressed::default()
        });
    }
    let (action, value) = data.split_once(':').unwrap_or((data, ""));
    if action == "undo" {
        return press_undo(app, user, value, shown).await;
    }
    let (Ok(id), true) = (Uuid::parse_str(value), matches!(action, "approve" | "delete")) else { return Ok(Pressed::default()) };
    let mut db = app.pool.begin().await?;
    let ids = waiting(&mut db, id).await?;
    let done = act(&mut db, if action == "approve" { "approve_trust" } else { "delete" }, &Chosen::Comments(ids), user.id).await?;
    let comment = Described::find(&mut db, id).await?;
    db.commit().await?;
    let Some((code, change)) = done.undo else {
        return Ok(Pressed { answer: HANDLED.into(), edited: outcome(&comment, state_of(&comment), shown), markup: None });
    };
    app.limits.comments.undo.put((user.id, code.clone()), change);
    let answer = match (action, done.visitors) {
        ("approve", 0) => "已核准，留言已公開。",
        ("approve", _) => "已核准，這位訪客之後免審核。",
        _ => "已刪除。",
    };
    let button = json!({ "text": "復原（10 分鐘內）", "callback_data": format!("comment:undo:{code}") });
    Ok(Pressed { answer: answer.into(), edited: outcome(&comment, answer, shown), markup: Some(json!({ "inline_keyboard": [[button]] })) })
}

async fn press_undo(app: &App, user: &User, code: &str, shown: &str) -> Result<Pressed, Error> {
    let key = (user.id, code.to_string());
    let Some(done) = app.limits.comments.undo.take(&key) else {
        let edited = Some(notices::escape(shown)).filter(|text| !text.is_empty());
        return Ok(Pressed { answer: "已經不能復原了。".into(), edited, markup: None });
    };
    let result = async {
        let mut db = app.pool.begin().await?;
        let (changed, _) = take_back(&mut db, &done, user.id).await?;
        let comment = match done.comments.first() {
            Some(&id) => Described::find(&mut db, id).await?.map(|comment| (id, comment)),
            None => None,
        };
        db.commit().await?;
        Ok::<_, sqlx::Error>((changed, comment))
    }
    .await;
    let (changed, found) = match result {
        Ok(result) => result,
        Err(error) => {
            app.limits.comments.undo.put(key, done);
            return Err(error.into());
        }
    };
    let (id, comment) = found.map_or((Uuid::nil(), None), |(id, comment)| (id, Some(comment)));
    match comment {
        Some(comment) if changed > 0 => Ok(Pressed {
            answer: "已復原。".into(),
            edited: Some(comment.message(notices::WAITING).html()),
            markup: notices::buttons(id, comment.is_pending),
        }),
        comment => {
            Ok(Pressed {
                answer: "之後已經有變動，沒有復原。".into(), edited: outcome(&comment, state_of(&comment), shown), markup: None
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_words_are_tidied() {
        assert_eq!(tidy_words(" 賭場 \n\nＣasino\ncasino\n").as_deref(), Ok("賭場\nＣasino"));
        assert!(tidy_words(&"字".repeat(51)).is_err());
        assert!(tidy_words(&(0..201).map(|n| n.to_string()).collect::<Vec<_>>().join("\n")).is_err());
    }
}
