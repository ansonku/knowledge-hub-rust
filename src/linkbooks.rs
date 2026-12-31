//! 連結本的規則：書、連結、分組。對應 linkbooks/services.py。
//! 呼叫的人都已經確認是可以使用管理功能的管理員。上鎖的順序固定是先書（依 id）、再連結。

use std::collections::{HashMap, HashSet};

use axum::{Json, http::StatusCode, response::IntoResponse};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Connection, FromRow, PgConnection};
use uuid::Uuid;

use crate::{
    addresses,
    connections::BOOKS,
    notices::now,
    text,
    web::{self, Error},
};

pub const MAX_ITEMS: usize = 500;
pub const MAX_IMPORT: usize = 200;
const TWICE: &str = "這個網址已經存過了。";
pub const STATUSES: [(&str, &str); 3] = [("active", "使用中"), ("old", "舊版"), ("broken", "打不開了")];
/// 看得到的連結本；`d` 是 documents_document。
pub const BOOK: &str =
    " d.presentation = 'links' AND NOT d.is_trashed AND EXISTS (SELECT 1 FROM linkbooks_linksettings WHERE id = 1 AND enabled) ";
pub const ACTIVE: &str = " l.deleted_at IS NULL ";
/// 移除後 24 小時內可以復原。
pub const REMOVED: &str = " l.deleted_at > now() - interval '24 hours' ";

#[derive(FromRow, Clone)]
pub struct Link {
    pub id: Uuid,
    pub document_id: Uuid,
    pub group_id: Option<Uuid>,
    pub title: String,
    pub purpose: String,
    pub url: String,
    pub url_key: String,
    pub status: String,
    pub starred: bool,
    created_at: DateTime<Utc>,
    pub content_updated_at: DateTime<Utc>,
    pub revision: i32,
    deleted_at: Option<DateTime<Utc>>,
    pub connection_id: Option<Uuid>,
    pub sent_title: String,
    pub sent_purpose: String,
    connection_name: Option<String>,
    client: Option<String>,
    pub book: String,
    is_trashed: bool,
    pub group_name: Option<String>,
    previous_urls: Vec<String>,
    previous_until: Vec<DateTime<Utc>>,
}

/// 後面接 WHERE。
pub const LINK: &str = "SELECT l.id, l.document_id, l.group_id, l.title, l.purpose, l.url, l.url_key, l.status, l.starred, l.created_at,
    l.content_updated_at, l.revision, l.deleted_at, l.connection_id, l.sent_title, l.sent_purpose, k.name AS connection_name, k.client,
    d.title AS book, d.is_trashed, g.name AS group_name,
    ARRAY(SELECT p.url FROM linkbooks_linkpreviousurl p WHERE p.item_id = l.id ORDER BY p.used_until DESC, p.id DESC) AS previous_urls,
    ARRAY(SELECT p.used_until FROM linkbooks_linkpreviousurl p WHERE p.item_id = l.id ORDER BY p.used_until DESC, p.id DESC) AS previous_until
    FROM linkbooks_linkitem l JOIN documents_document d ON d.id = l.document_id LEFT JOIN linkbooks_linkgroup g ON g.id = l.group_id
    LEFT JOIN linkbooks_linkconnection k ON k.id = l.connection_id ";

impl Link {
    pub fn payload(&self) -> Value {
        let previous = self.previous_urls.iter().zip(&self.previous_until);
        json!({
            "id": self.id, "document": self.document_id, "group": self.group_id, "title": self.title, "purpose": self.purpose,
            "url": self.url, "status": self.status, "starred": self.starred, "created_at": web::time(self.created_at),
            "updated_at": web::time(self.content_updated_at), "revision": self.revision,
            "connection": self.connection_id.map(|id| {
                json!({ "id": id, "name": self.connection_name, "tool": BOOKS.tool_name(self.client.as_deref().unwrap_or("")) })
            }),
            "previous": previous.map(|(url, until)| json!({ "url": url, "used_until": web::time(*until) })).collect::<Vec<_>>(),
        })
    }

    /// 可能在另一本的連結，要附上在哪裡。
    pub fn with_book(&self) -> Value {
        let mut body = self.payload();
        body["book"] = json!(self.book);
        body["group_name"] = json!(self.group_name.as_deref().unwrap_or(""));
        body
    }

    pub fn with_until(&self) -> Value {
        let mut body = self.payload();
        body["until"] = json!(self.deleted_at.map(|at| web::time(at + Duration::hours(24))));
        body
    }

    pub fn status_label(&self) -> &'static str {
        STATUSES.iter().find(|(value, _)| *value == self.status).map_or("", |(_, label)| label)
    }

    /// 看得到的書裡的一個連結。`which` 是 ACTIVE 或 REMOVED；`lock` 時鎖到交易結束。
    pub async fn find(db: &mut PgConnection, id: Uuid, which: &str, lock: bool) -> Result<Link, Error> {
        let end = if lock { "FOR UPDATE OF l" } else { "" };
        let sql = format!("{LINK} WHERE l.id = $1 AND {which} AND {BOOK} {end}");
        sqlx::query_as(AssertSqlSafe(sql)).bind(id).fetch_optional(db).await?.ok_or(Error::Missing("LinkItem"))
    }

    pub async fn by_id(db: &mut PgConnection, id: Uuid) -> sqlx::Result<Link> {
        sqlx::query_as(AssertSqlSafe(format!("{LINK} WHERE l.id = $1"))).bind(id).fetch_one(db).await
    }
}

/// 同一個網址存在哪裡。
pub struct Twin {
    pub state: &'static str,
    pub item: Link,
}

pub enum Problem {
    /// 網址已經存過。
    Twice(Option<Box<Twin>>),
    /// 同時有人改過；內容是現在的樣子。
    Changed(Box<Link>),
    Other(Error),
}

impl From<Error> for Problem {
    fn from(error: Error) -> Self {
        Problem::Other(error)
    }
}

impl From<sqlx::Error> for Problem {
    fn from(error: sqlx::Error) -> Self {
        Problem::Other(error.into())
    }
}

impl From<Problem> for Error {
    fn from(problem: Problem) -> Self {
        let body = match problem {
            Problem::Other(error) => return error,
            Problem::Twice(twin) => {
                let mut body = json!({ "detail": TWICE, "code": "duplicate_link" });
                if let Some(twin) = twin {
                    body["state"] = json!(twin.state);
                    body["item"] = twin.item.with_book();
                }
                body
            }
            Problem::Changed(item) => {
                json!({ "detail": "這個連結已經被別人改過。請確認後再存。", "code": "link_changed", "item": item.payload() })
            }
        };
        (StatusCode::CONFLICT, Json(body)).into_response().into()
    }
}

fn bad(name: &str, problem: &str) -> Error {
    Error::Invalid(json!({ name: problem }))
}

fn conflict(text: &str) -> Error {
    Error::Status(StatusCode::CONFLICT, text.into())
}

fn links_changed() -> Error {
    conflict("有些連結已經被移除或搬走，全部都還沒有改。請重新整理後再試一次。")
}

fn is_twice(error: &sqlx::Error) -> bool {
    error.as_database_error().is_some_and(|error| error.is_unique_violation())
}

// ---- 尋找 ----------------------------------------------------------------------------------

/// 鎖住這些書，回傳書名；少一本就是 404。
pub async fn lock_books(db: &mut PgConnection, ids: &[Uuid]) -> Result<HashMap<Uuid, String>, Error> {
    let sql = format!("SELECT d.id, d.title FROM documents_document d WHERE d.id = ANY($1) AND {BOOK} ORDER BY d.id FOR UPDATE");
    let found: Vec<(Uuid, String)> = sqlx::query_as(AssertSqlSafe(sql)).bind(ids).fetch_all(db).await?;
    let found: HashMap<_, _> = found.into_iter().collect();
    if ids.iter().all(|id| found.contains_key(id)) { Ok(found) } else { Err(Error::NoPage) }
}

/// 看得到的分組：底下有連結的。連結都移除的分組先藏起來。
pub async fn groups_of(db: &mut PgConnection, books: &[Uuid]) -> sqlx::Result<Vec<(Uuid, Uuid, String)>> {
    sqlx::query_as(
        "SELECT g.id, g.document_id, g.name FROM linkbooks_linkgroup g WHERE g.document_id = ANY($1)
            AND EXISTS (SELECT 1 FROM linkbooks_linkitem l WHERE l.group_id = g.id AND l.deleted_at IS NULL)
         ORDER BY g.position, g.name, g.id",
    )
    .bind(books)
    .fetch_all(db)
    .await
}

pub async fn twin_of(db: &mut PgConnection, key: &str, besides: Option<Uuid>) -> sqlx::Result<Option<Twin>> {
    let other = "l.id <> coalesce($2, '00000000-0000-0000-0000-000000000000')";
    let kept = format!("{LINK} WHERE l.url_key = $1 AND {ACTIVE} AND {other} LIMIT 1");
    let removed = format!("{LINK} WHERE l.url_key = $1 AND {REMOVED} AND NOT d.is_trashed AND {other} ORDER BY l.deleted_at DESC LIMIT 1");
    let earlier = format!(
        "{LINK} JOIN linkbooks_linkpreviousurl old ON old.item_id = l.id WHERE old.url_key = $1 AND {ACTIVE} AND NOT d.is_trashed AND {other}
         ORDER BY old.used_until DESC, old.id DESC LIMIT 1"
    );
    for (state, sql) in [("active", kept), ("removed", removed), ("previous", earlier)] {
        let found: Option<Link> = sqlx::query_as(AssertSqlSafe(sql)).bind(key).bind(besides).fetch_optional(&mut *db).await?;
        if let Some(item) = found {
            return Ok(Some(Twin { state: if state == "active" && item.is_trashed { "trashed" } else { state }, item }));
        }
    }
    Ok(None)
}

// ---- 使用者輸入的文字 ------------------------------------------------------------------------

/// 一行，用搜尋的寫法，換一種系統打的字也找得到。
pub fn clean(value: &str) -> String {
    text::normalize(value)
}

pub fn address(value: &str) -> Result<String, Error> {
    addresses::checked(value).map_err(|problem| bad("url", &problem))
}

pub fn title_of(value: &str) -> Result<String, Error> {
    let title = clean(value);
    if title.is_empty() { Err(bad("title", "請輸入標題。")) } else { Ok(title) }
}

// ---- 修改 ----------------------------------------------------------------------------------

pub async fn touch(db: &mut PgConnection, books: &[Uuid]) -> sqlx::Result<()> {
    sqlx::query("UPDATE documents_document SET updated_at = clock_timestamp() WHERE id = ANY($1)").bind(books).execute(db).await?;
    Ok(())
}

/// 書裡叫這個名稱的分組，沒有就加在最後；沒有名稱就是沒有分組。
pub async fn group_named(db: &mut PgConnection, book: Uuid, name: &str) -> sqlx::Result<Option<Uuid>> {
    let name = clean(name);
    if name.is_empty() {
        return Ok(None);
    }
    let found: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM linkbooks_linkgroup WHERE document_id = $1 AND upper(name) = upper($2) ORDER BY position, name, id LIMIT 1",
    )
    .bind(book)
    .bind(&name)
    .fetch_optional(&mut *db)
    .await?;
    if found.is_some() {
        return Ok(found);
    }
    sqlx::query_scalar(
        "INSERT INTO linkbooks_linkgroup (id, document_id, name, position)
         VALUES ($1, $2, $3, (SELECT coalesce(max(position) + 1, 0) FROM linkbooks_linkgroup WHERE document_id = $2)) RETURNING id",
    )
    .bind(Uuid::new_v4())
    .bind(book)
    .bind(name)
    .fetch_one(db)
    .await
    .map(Some)
}

/// 分組和最後一個連結一起消失。已移除的連結仍然保留它的分組，復原時才回得去。
async fn tidy(db: &mut PgConnection, books: &[Uuid]) -> sqlx::Result<()> {
    sqlx::query(
        "DELETE FROM linkbooks_linkgroup g WHERE g.document_id = ANY($1)
            AND NOT EXISTS (SELECT 1 FROM linkbooks_linkitem l WHERE l.group_id = g.id)",
    )
    .bind(books)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn check_room(db: &mut PgConnection, book: Uuid, more: usize) -> Result<(), Error> {
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM linkbooks_linkitem WHERE document_id = $1 AND deleted_at IS NULL")
        .bind(book)
        .fetch_one(db)
        .await?;
    if count as usize + more <= MAX_ITEMS {
        return Ok(());
    }
    Err(bad("detail", &format!("一本最多 {MAX_ITEMS} 個連結，請另外建立一本。")))
}

/// 移除滿一天的連結。加入或移除連結時執行，清理圖片時也會做（images.rs）。
pub async fn purge(db: &mut PgConnection) -> sqlx::Result<()> {
    const OLD: &str = "deleted_at <= now() - interval '24 hours'";
    let sql = format!("DELETE FROM linkbooks_linkpreviousurl WHERE item_id IN (SELECT id FROM linkbooks_linkitem WHERE {OLD})");
    sqlx::query(AssertSqlSafe(sql)).execute(&mut *db).await?;
    let gone = sqlx::query(AssertSqlSafe(format!("DELETE FROM linkbooks_linkitem WHERE {OLD}"))).execute(&mut *db).await?;
    if gone.rows_affected() > 0 {
        sqlx::query("DELETE FROM linkbooks_linkgroup g WHERE NOT EXISTS (SELECT 1 FROM linkbooks_linkitem l WHERE l.group_id = g.id)")
            .execute(db)
            .await?;
    }
    Ok(())
}

/// 要加入的連結。
#[derive(Default, Clone)]
pub struct New {
    pub url: String,
    pub title: String,
    pub purpose: String,
    pub group: String,
    pub status: Option<String>,
    pub starred: bool,
    /// 由哪個連線加的，以及文件在來源的更新時間。
    pub connection: Option<(Uuid, DateTime<Utc>)>,
}

/// 檢查並存進書裡；網址重複時由資料庫擋下。
pub async fn insert(db: &mut PgConnection, actor: Uuid, book: Uuid, new: &New, at: DateTime<Utc>) -> Result<Uuid, Problem> {
    let url = address(&new.url)?;
    let group = group_named(db, book, &new.group).await?;
    let (title, purpose, key) = (title_of(&new.title)?, clean(&new.purpose), addresses::key_of(&url));
    let sent = new.connection.is_some();
    let id = Uuid::new_v4();
    let mut attempt = db.begin().await?;
    let done = sqlx::query(
        "INSERT INTO linkbooks_linkitem (id, document_id, group_id, title, purpose, url, url_key, status, starred, created_by_id, created_at,
            content_updated_at, revision, connection_id, sent_title, sent_purpose)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, 0, $13, $14, $15)",
    )
    .bind(id)
    .bind(book)
    .bind(group)
    .bind(&title)
    .bind(&purpose)
    .bind(url)
    .bind(&key)
    .bind(new.status.as_deref().unwrap_or("active"))
    .bind(new.starred)
    .bind(actor)
    .bind(at)
    .bind(new.connection.map_or(at, |(_, when)| when))
    .bind(new.connection.map(|(id, _)| id))
    .bind(if sent { title.as_str() } else { "" })
    .bind(if sent { purpose.as_str() } else { "" })
    .execute(&mut *attempt)
    .await;
    match done {
        Ok(_) => attempt.commit().await?,
        Err(error) if is_twice(&error) => {
            attempt.rollback().await?;
            return Err(Problem::Twice(twin_of(db, &key, None).await?.map(Box::new)));
        }
        Err(error) => return Err(error.into()),
    }
    Ok(id)
}

pub async fn add(db: &mut PgConnection, actor: Uuid, book: Uuid, new: &New) -> Result<Uuid, Problem> {
    lock_books(db, &[book]).await?;
    purge(db).await?;
    check_room(db, book, 1).await?;
    // 先看輸入對不對，再看有沒有重複。
    let key = addresses::key_of(&address(&new.url)?);
    title_of(&new.title)?;
    if let Some(twin) = twin_of(db, &key, None).await?.filter(|twin| twin.state != "previous") {
        return Err(Problem::Twice(Some(Box::new(twin))));
    }
    let id = insert(db, actor, book, new, now()).await?;
    touch(db, &[book]).await?;
    Ok(id)
}

/// 每個網址加進來會怎樣；不存任何東西。
pub async fn check(db: &mut PgConnection, urls: &[String]) -> sqlx::Result<Vec<Value>> {
    let (mut seen, mut result) = (HashSet::new(), Vec::new());
    for url in urls {
        let key = match addresses::checked(url) {
            Ok(url) => addresses::key_of(&url),
            Err(problem) => {
                result.push(json!({ "url": url, "state": "invalid", "detail": problem, "item": null }));
                continue;
            }
        };
        let twin = twin_of(db, &key, None).await?;
        let state = if seen.contains(&key) { "repeated" } else { twin.as_ref().map_or("new", |twin| twin.state) };
        seen.insert(key);
        result.push(json!({ "url": url, "state": state, "item": twin.map(|twin| twin.item.with_book()) }));
    }
    Ok(result)
}

/// 全部加入，或全部不加並說明每一行的問題。第一行當成最新的。
pub async fn import(db: &mut PgConnection, actor: Uuid, book: Uuid, rows: &[New]) -> Result<(), Error> {
    lock_books(db, &[book]).await?;
    purge(db).await?;
    check_room(db, book, rows.len()).await?;
    let (now, mut seen, mut errors) = (now(), HashSet::new(), Vec::new());
    for (index, row) in rows.iter().enumerate() {
        let checked = address(&row.url).and_then(|url| title_of(&row.title).map(|_| addresses::key_of(&url)));
        let problem = match checked {
            Ok(key) => {
                let twin = twin_of(db, &key, None).await?;
                let is_twice = twin.is_some_and(|twin| twin.state != "previous");
                (!seen.insert(key) || is_twice).then(|| TWICE.to_string())
            }
            Err(Error::Invalid(detail)) => {
                let texts = detail.as_object().into_iter().flat_map(|detail| detail.values()).filter_map(Value::as_str);
                // Django 版把文字拆成一個一個字再用空白接起來，這裡照做。
                Some(texts.flat_map(str::chars).map(String::from).collect::<Vec<_>>().join(" "))
            }
            Err(error) => return Err(error),
        };
        errors.extend(problem.map(|problem| json!({ "index": index.to_string(), "detail": problem })));
    }
    if !errors.is_empty() {
        return Err(Error::Invalid(json!({ "detail": "有些連結不能加入，全部都還沒有存。", "items": errors })));
    }
    for (index, row) in rows.iter().enumerate() {
        match insert(db, actor, book, row, now - Duration::microseconds(index as i64)).await {
            Ok(_) => {}
            Err(Problem::Twice(_)) => return Err(conflict(TWICE)),
            Err(problem) => return Err(problem.into()),
        }
    }
    touch(db, &[book]).await?;
    Ok(())
}

/// 一個連結要改的部分。
#[derive(Default)]
pub struct Change {
    pub title: Option<String>,
    pub purpose: Option<String>,
    pub url: Option<String>,
    pub group: Option<String>,
    pub status: Option<String>,
    pub starred: Option<bool>,
    pub document: Option<Uuid>,
    /// `Some(None)` 是不再屬於任何連線。
    pub connection: Option<Option<Uuid>>,
    pub revision: Option<i64>,
}

pub async fn save(db: &mut PgConnection, item: &Link) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE linkbooks_linkitem SET document_id = $2, group_id = $3, title = $4, purpose = $5, url = $6, url_key = $7, status = $8,
            starred = $9, content_updated_at = $10, revision = $11, connection_id = $12, sent_title = $13, sent_purpose = $14 WHERE id = $1",
    )
    .bind(item.id)
    .bind(item.document_id)
    .bind(item.group_id)
    .bind(&item.title)
    .bind(&item.purpose)
    .bind(&item.url)
    .bind(&item.url_key)
    .bind(&item.status)
    .bind(item.starred)
    .bind(item.content_updated_at)
    .bind(item.revision)
    .bind(item.connection_id)
    .bind(&item.sent_title)
    .bind(&item.sent_purpose)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn change(db: &mut PgConnection, actor: Uuid, id: Uuid, data: Change) -> Result<(), Problem> {
    let source = Link::find(db, id, ACTIVE, false).await?.document_id;
    let target = data.document.unwrap_or(source);
    lock_books(db, &[source, target]).await?;
    let before = Link::find(db, id, ACTIVE, true).await?;
    if before.document_id != source {
        return Err(Problem::Changed(Box::new(before))); // 兩次讀取之間被別人搬走
    }
    let mut item = before.clone();
    if let Some(title) = &data.title {
        item.title = title_of(title)?;
    }
    if let Some(purpose) = &data.purpose {
        item.purpose = clean(purpose);
    }
    if let Some(url) = &data.url {
        item.url = address(url)?;
        item.url_key = addresses::key_of(&item.url);
    }
    let is_new_content = (&item.title, &item.purpose, &item.url) != (&before.title, &before.purpose, &before.url);
    if is_new_content {
        if data.revision != Some(before.revision.into()) {
            return Err(Problem::Changed(Box::new(before)));
        }
        item.revision += 1;
        item.content_updated_at = now();
    }
    if target != source {
        check_room(db, target, 1).await?;
        item.document_id = target;
        item.group_id = group_named(db, target, before.group_name.as_deref().unwrap_or("")).await?;
    }
    if let Some(group) = &data.group {
        item.group_id = group_named(db, target, group).await?;
    }
    item.status = data.status.unwrap_or(item.status);
    item.starred = data.starred.unwrap_or(item.starred);
    if let Some(wanted) = data.connection.filter(|wanted| *wanted != before.connection_id) {
        // 只能交給自己的連線：接手的工具會知道標題和網址。
        let sql = "SELECT EXISTS (SELECT 1 FROM linkbooks_linkconnection WHERE id = $1 AND user_id = $2)";
        let is_mine: bool = sqlx::query_scalar(sql).bind(wanted).bind(actor).fetch_one(&mut *db).await?;
        if wanted.is_some() && !is_mine {
            return Err(bad("connection", "找不到這個連線。").into());
        }
        item.connection_id = wanted;
    }
    let is_new_page = item.url_key != before.url_key;
    if is_new_page
        && let Some(twin) = twin_of(db, &item.url_key, Some(id)).await?
        && matches!(twin.state, "active" | "trashed")
    {
        return Err(Problem::Twice(Some(Box::new(twin))));
    }
    let mut attempt = db.begin().await?;
    match save(&mut attempt, &item).await {
        Ok(()) => attempt.commit().await?,
        Err(error) if is_twice(&error) => {
            attempt.rollback().await?;
            return Err(Problem::Twice(twin_of(db, &item.url_key, Some(id)).await?.map(Box::new)));
        }
        Err(error) => return Err(error.into()),
    }
    if is_new_page {
        // 換回以前的網址時，從紀錄裡拿掉。
        sqlx::query("DELETE FROM linkbooks_linkpreviousurl WHERE item_id = $1 AND url_key = $2")
            .bind(id)
            .bind(&item.url_key)
            .execute(&mut *db)
            .await?;
        sqlx::query("INSERT INTO linkbooks_linkpreviousurl (item_id, url, url_key, used_until) VALUES ($1, $2, $3, clock_timestamp())")
            .bind(id)
            .bind(&before.url)
            .bind(&before.url_key)
            .execute(&mut *db)
            .await?;
    }
    tidy(db, &[source, target]).await?;
    if is_new_content || target != source {
        touch(db, &[source, target]).await?;
    }
    Ok(())
}

/// 批次修改的一行。
#[derive(Default)]
pub struct Row {
    pub id: Uuid,
    pub group: Option<String>,
    pub status: Option<String>,
    pub document: Option<Uuid>,
}

async fn places(db: &mut PgConnection, ids: &[Uuid]) -> sqlx::Result<HashMap<Uuid, Uuid>> {
    let sql = format!(
        "SELECT l.id, l.document_id FROM linkbooks_linkitem l JOIN documents_document d ON d.id = l.document_id
         WHERE l.id = ANY($1) AND {ACTIVE} AND {BOOK}"
    );
    let found: Vec<(Uuid, Uuid)> = sqlx::query_as(AssertSqlSafe(sql)).bind(ids).fetch_all(db).await?;
    Ok(found.into_iter().collect())
}

/// 鎖住這些連結；和剛才讀到的位置不同時，什麼都不改。
async fn lock_links(db: &mut PgConnection, places: &HashMap<Uuid, Uuid>) -> Result<HashMap<Uuid, Link>, Error> {
    let ids: Vec<Uuid> = places.keys().copied().collect();
    let sql = format!("{LINK} WHERE l.id = ANY($1) AND {ACTIVE} ORDER BY l.id FOR UPDATE OF l");
    let found: Vec<Link> = sqlx::query_as(AssertSqlSafe(sql)).bind(ids).fetch_all(db).await?;
    let found: HashMap<Uuid, Link> = found.into_iter().map(|item| (item.id, item)).collect();
    let is_same = found.len() == places.len() && found.values().all(|item| places.get(&item.id) == Some(&item.document_id));
    if is_same { Ok(found) } else { Err(links_changed()) }
}

/// 很多連結的分組、狀態和所在的書：全部改或全部不改。`order` 是分組名稱的順序，用在連結最後所在的書。
pub async fn change_many(db: &mut PgConnection, rows: &[Row], order: &[String]) -> Result<usize, Error> {
    let ids: HashSet<Uuid> = rows.iter().map(|row| row.id).collect();
    if ids.len() != rows.len() {
        return Err(bad("items", "同一個連結不能出現兩次。"));
    }
    let sources = places(db, &ids.into_iter().collect::<Vec<_>>()).await?;
    if sources.len() != rows.len() {
        return Err(links_changed());
    }
    let mut targets: Vec<Uuid> = rows.iter().map(|row| row.document.unwrap_or(sources[&row.id])).collect();
    targets.sort_unstable();
    targets.dedup();
    let books: Vec<Uuid> = sources.values().chain(&targets).copied().collect::<HashSet<_>>().into_iter().collect();
    lock_books(db, &books).await?;
    let mut items = lock_links(db, &sources).await?;
    let (mut groups, mut moved) = (HashMap::new(), HashSet::new());
    for row in rows {
        let Some(item) = items.get_mut(&row.id) else { continue };
        let (source, target) = (item.document_id, row.document.unwrap_or(item.document_id));
        if target != source {
            moved.extend([source, target]);
            item.document_id = target;
        }
        if row.group.is_some() || target != source {
            let name = clean(row.group.as_deref().or(item.group_name.as_deref()).unwrap_or(""));
            let key = (target, text::fold(&name));
            item.group_id = match groups.get(&key) {
                Some(group) => *group,
                None => {
                    let group = group_named(db, target, &name).await?;
                    groups.insert(key, group);
                    group
                }
            };
        }
        if let Some(status) = &row.status {
            item.status = status.clone();
        }
        save(db, item).await?;
    }
    for target in targets.iter().filter(|target| moved.contains(*target)) {
        check_room(db, *target, 0).await?;
    }
    tidy(db, &books).await?;
    if !order.is_empty() {
        let place: HashMap<String, usize> = order.iter().enumerate().map(|(at, name)| (text::fold(&clean(name)), at)).collect();
        for target in &targets {
            let mut kept: Vec<(Uuid, String)> =
                sqlx::query_as("SELECT id, name FROM linkbooks_linkgroup WHERE document_id = $1 ORDER BY position, name, id")
                    .bind(target)
                    .fetch_all(&mut *db)
                    .await?;
            kept.sort_by_key(|(_, name)| place.get(&text::fold(name)).copied().unwrap_or(place.len()));
            arrange(db, &kept.into_iter().map(|(id, _)| id).collect::<Vec<_>>()).await?;
        }
    }
    touch(db, &moved.into_iter().collect::<Vec<_>>()).await?;
    Ok(rows.len())
}

async fn arrange(db: &mut PgConnection, groups: &[Uuid]) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE linkbooks_linkgroup g SET position = w.at - 1 FROM unnest($1::uuid[]) WITH ORDINALITY AS w(id, at) WHERE g.id = w.id",
    )
    .bind(groups)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn remove(db: &mut PgConnection, id: Uuid) -> Result<(), Error> {
    let book = Link::find(db, id, ACTIVE, false).await?.document_id;
    lock_books(db, &[book]).await?;
    purge(db).await?;
    Link::find(db, id, ACTIVE, true).await?;
    sqlx::query("UPDATE linkbooks_linkitem SET deleted_at = clock_timestamp() WHERE id = $1").bind(id).execute(&mut *db).await?;
    touch(db, &[book]).await?;
    Ok(())
}

pub async fn restore(db: &mut PgConnection, id: Uuid) -> Result<(), Problem> {
    let book = Link::find(db, id, REMOVED, false).await?.document_id;
    lock_books(db, &[book]).await?;
    let item = Link::find(db, id, REMOVED, true).await?;
    check_room(db, book, 1).await?;
    let mut attempt = db.begin().await?;
    match sqlx::query("UPDATE linkbooks_linkitem SET deleted_at = NULL WHERE id = $1").bind(id).execute(&mut *attempt).await {
        Ok(_) => attempt.commit().await?,
        Err(error) if is_twice(&error) => {
            attempt.rollback().await?;
            return Err(Problem::Twice(twin_of(db, &item.url_key, Some(id)).await?.map(Box::new)));
        }
        Err(error) => return Err(error.into()),
    }
    touch(db, &[book]).await?;
    Ok(())
}

pub async fn remove_many(db: &mut PgConnection, ids: &[Uuid]) -> Result<usize, Error> {
    let ids: Vec<Uuid> = ids.iter().copied().collect::<HashSet<_>>().into_iter().collect();
    let sources = places(db, &ids).await?;
    if sources.len() != ids.len() {
        return Err(links_changed());
    }
    let books: Vec<Uuid> = sources.values().copied().collect();
    lock_books(db, &books).await?;
    purge(db).await?;
    lock_links(db, &sources).await?;
    sqlx::query("UPDATE linkbooks_linkitem SET deleted_at = now() WHERE id = ANY($1)").bind(&ids).execute(&mut *db).await?;
    touch(db, &books).await?;
    Ok(ids.len())
}

/// 復原還能復原的，回傳數量，以及網址又被加過而沒有復原的標題。兩個相同的網址只復原最後移除的。
pub async fn restore_many(db: &mut PgConnection, ids: &[Uuid]) -> Result<(usize, Vec<String>), Error> {
    let which = format!("l.id = ANY($1) AND {REMOVED} AND {BOOK}");
    let sql =
        format!("SELECT DISTINCT l.document_id FROM linkbooks_linkitem l JOIN documents_document d ON d.id = l.document_id WHERE {which}");
    let books: Vec<Uuid> = sqlx::query_scalar(AssertSqlSafe(sql)).bind(ids).fetch_all(&mut *db).await?;
    lock_books(db, &books).await?;
    let sql = format!("{LINK} WHERE {which} ORDER BY l.deleted_at DESC, l.id FOR UPDATE OF l");
    let items: Vec<Link> = sqlx::query_as(AssertSqlSafe(sql)).bind(ids).fetch_all(&mut *db).await?;
    if items.is_empty() {
        return Err(conflict("這些連結已經復原或清掉了，請重新整理。"));
    }
    let keys: Vec<&str> = items.iter().map(|item| item.url_key.as_str()).collect();
    let taken: Vec<String> = sqlx::query_scalar("SELECT url_key FROM linkbooks_linkitem WHERE url_key = ANY($1) AND deleted_at IS NULL")
        .bind(keys)
        .fetch_all(&mut *db)
        .await?;
    let mut taken: HashSet<String> = taken.into_iter().collect();
    let (back, skipped): (Vec<&Link>, Vec<&Link>) = items.iter().partition(|item| taken.insert(item.url_key.clone()));
    let mut wanted: HashMap<Uuid, usize> = HashMap::new();
    for item in &back {
        *wanted.entry(item.document_id).or_default() += 1;
    }
    for (book, more) in &wanted {
        check_room(db, *book, *more).await?;
    }
    let ids: Vec<Uuid> = back.iter().map(|item| item.id).collect();
    sqlx::query("UPDATE linkbooks_linkitem SET deleted_at = NULL WHERE id = ANY($1)").bind(ids).execute(&mut *db).await.map_err(
        |error| {
            if is_twice(&error) {
                conflict("有些網址剛剛又被加進來，全部都還沒有復原。請再試一次。")
            } else {
                error.into()
            }
        },
    )?;
    touch(db, &wanted.into_keys().collect::<Vec<_>>()).await?;
    Ok((back.len(), skipped.into_iter().map(|item| item.title.clone()).collect()))
}

/// `rows` 是看得到的每個分組的新順序和新名稱；同名的合併成一個。分組有變動時什麼都不改。
pub async fn arrange_groups(db: &mut PgConnection, book: Uuid, rows: &[(Uuid, String)]) -> Result<(), Error> {
    lock_books(db, &[book]).await?;
    let shown: HashSet<Uuid> = groups_of(db, &[book]).await?.into_iter().map(|(id, _, _)| id).collect();
    if rows.len() != shown.len() || rows.iter().map(|(id, _)| *id).collect::<HashSet<_>>() != shown {
        return Err(conflict("分組已經有變動，請重新整理後再調整。"));
    }
    let all: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id, name FROM linkbooks_linkgroup WHERE document_id = $1 ORDER BY position, name, id")
            .bind(book)
            .fetch_all(&mut *db)
            .await?;
    let wanted = rows.iter().map(|(id, name)| (*id, clean(name))).chain(all.into_iter().filter(|(id, _)| !shown.contains(id)));
    let (mut kept, mut first): (Vec<(Uuid, String)>, HashMap<String, Uuid>) = Default::default();
    for (id, name) in wanted {
        if name.is_empty() {
            return Err(bad("name", "請輸入分組名稱。"));
        }
        match first.get(&text::fold(&name)) {
            Some(same) => {
                sqlx::query("UPDATE linkbooks_linkitem SET group_id = $2 WHERE group_id = $1")
                    .bind(id)
                    .bind(same)
                    .execute(&mut *db)
                    .await?;
                sqlx::query("DELETE FROM linkbooks_linkgroup WHERE id = $1").bind(id).execute(&mut *db).await?;
            }
            None => {
                first.insert(text::fold(&name), id);
                kept.push((id, name));
            }
        }
    }
    let (ids, names): (Vec<Uuid>, Vec<String>) = kept.into_iter().unzip();
    // 兩個分組可能互換名稱，所以舊的先讓開。
    sqlx::query("UPDATE linkbooks_linkgroup SET name = replace(id::text, '-', '') WHERE id = ANY($1)").bind(&ids).execute(&mut *db).await?;
    sqlx::query("UPDATE linkbooks_linkgroup g SET name = w.name FROM unnest($1::uuid[], $2::text[]) AS w(id, name) WHERE g.id = w.id")
        .bind(&ids)
        .bind(names)
        .execute(&mut *db)
        .await?;
    arrange(db, &ids).await?;
    Ok(())
}
