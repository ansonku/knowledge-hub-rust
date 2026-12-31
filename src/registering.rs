//! 連接的 AI 工具可以對連結做什麼。對應 linkbooks/registering.py。
//! 它只看得到勾選的書，以及裡面由它自己加的連結；碰到其他的一律回答 TAKEN，不說標題和位置。
//! 上鎖的順序：連線、書、連結。

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Connection, PgConnection, Postgres, QueryBuilder};
use uuid::Uuid;

use crate::{
    addresses,
    connections::{BOOKS, Tool},
    linkbooks::{self, ACTIVE, BOOK, Change, LINK, Link, New, Problem, REMOVED},
    notices::now,
    publication::like,
    text,
    web::Error,
};

const TAKEN: &str = "這個網址已經存過，不能由這個連線更新。要改由這個連線更新，請到網站編輯那個連結。";
const NOT_MINE: &str = "找不到這個連線加過的連結。";
const BUSY: &str = "這個連結同時有別的變動，請再試一次。";
pub const MAX_FOUND: i64 = 50;

/// 什麼都沒有存；文字說明原因。
pub enum Stop {
    Refused(String),
    Failed(Error),
}

impl<E: Into<Error>> From<E> for Stop {
    fn from(error: E) -> Self {
        Stop::Failed(error.into())
    }
}

fn refuse<T>(text: impl Into<String>) -> Result<T, Stop> {
    Err(Stop::Refused(text.into()))
}

type Said = Result<String, Stop>;

/// 鎖住連線，並確認還是同一次登入。
async fn hold(db: &mut PgConnection, tool: &Tool) -> Result<Tool, Stop> {
    match Tool::lock(&BOOKS, db, tool.user_id, tool.id).await {
        Ok(row) if row.grant_id == tool.grant_id => Ok(row),
        Ok(_) | Err(Error::NoPage) => refuse("這個連線已經停用。"),
        Err(error) => Err(error.into()),
    }
}

/// 勾選而且看得到的書。
async fn books_of(db: &mut PgConnection, tool: &Tool) -> sqlx::Result<Vec<(Uuid, String)>> {
    let sql = format!("SELECT d.id, d.title FROM documents_document d WHERE d.id = ANY($1) AND {BOOK} ORDER BY d.title, d.id");
    sqlx::query_as(AssertSqlSafe(sql)).bind(&tool.books).fetch_all(db).await
}

/// 這個連線加的連結；後面接其他條件。
fn mine(start: &str, tool: &Tool) -> QueryBuilder<Postgres> {
    let mut sql = QueryBuilder::new(start);
    sql.push(" WHERE ").push(ACTIVE).push(" AND ").push(BOOK).push(" AND l.connection_id = ").push_bind(tool.id);
    sql.push(" AND l.document_id = ANY(").push_bind(tool.books.clone()).push(")");
    sql
}

async fn own_item(db: &mut PgConnection, tool: &Tool, url: &str) -> Result<Option<Link>, Error> {
    let key = addresses::key_of(&linkbooks::address(url)?);
    let mut sql = mine(LINK, tool);
    sql.push(" AND l.url_key = ").push_bind(key);
    Ok(sql.build_query_as().fetch_optional(db).await?)
}

// ---- 讀取 ----------------------------------------------------------------------------------

pub async fn list_books(db: &mut PgConnection, tool: &Tool) -> sqlx::Result<Value> {
    let books = books_of(db, tool).await?;
    let groups = linkbooks::groups_of(db, &books.iter().map(|(id, _)| *id).collect::<Vec<_>>()).await?;
    let show = |(id, title): &(Uuid, String)| {
        let names: Vec<&str> = groups.iter().filter(|(_, book, _)| book == id).map(|(_, _, name)| name.as_str()).collect();
        json!({ "id": id, "title": title, "default": Some(*id) == tool.default_book_id, "groups": names })
    };
    Ok(json!({ "books": books.iter().map(show).collect::<Vec<_>>() }))
}

pub async fn find_links(db: &mut PgConnection, tool: &Tool, query: &str, limit: i64) -> sqlx::Result<Value> {
    let search = |start: &str| {
        let mut sql = mine(start, tool);
        for term in text::terms_of(query) {
            for (at, place) in ["l.title", "l.purpose", "l.url"].iter().enumerate() {
                sql.push(if at == 0 { " AND (" } else { " OR " });
                sql.push("upper(").push(place).push(") LIKE upper(").push_bind(like(&term)).push(")");
            }
            sql.push(")");
        }
        sql
    };
    let count = "SELECT count(*) FROM linkbooks_linkitem l JOIN documents_document d ON d.id = l.document_id";
    let count: i64 = search(count).build_query_scalar().fetch_one(&mut *db).await?;
    let mut sql = search(LINK);
    sql.push(" ORDER BY l.content_updated_at DESC, l.id LIMIT ").push_bind(limit.min(MAX_FOUND));
    let found: Vec<Link> = sql.build_query_as().fetch_all(db).await?;
    let show = |item: &Link| {
        json!({
            "title": item.title, "purpose": item.purpose, "url": item.url, "book": item.book, "status": item.status,
            "updated_at": item.content_updated_at.to_rfc3339_opts(SecondsFormat::Secs, false),
        })
    };
    Ok(json!({ "count": count, "links": found.iter().map(show).collect::<Vec<_>>() }))
}

// ---- 寫入 ----------------------------------------------------------------------------------

/// 工具要登記的內容。
pub struct Given {
    pub url: String,
    pub title: String,
    pub purpose: Option<String>,
    pub book: String,
    pub group: String,
    pub updated_at: Option<DateTime<Utc>>,
}

async fn choose_book(db: &mut PgConnection, tool: &Tool, wanted: &str) -> Result<Uuid, Stop> {
    let books = books_of(db, tool).await?;
    if wanted.is_empty() {
        let usual = books.iter().find(|(id, _)| Some(*id) == tool.default_book_id);
        return usual.map_or_else(|| refuse("預設的連結本現在不能使用，請指定要放進哪一本，或到網站的個人設定更改。"), |(id, _)| Ok(*id));
    }
    if let Some((id, _)) = books.iter().find(|(id, _)| id.to_string() == wanted) {
        return Ok(*id);
    }
    let wanted = text::fold(&linkbooks::clean(wanted));
    let mut same = books.iter().filter(|(_, title)| text::fold(title) == wanted);
    match (same.next(), same.next()) {
        (Some((id, _)), None) => Ok(*id),
        _ => refuse("找不到這本連結本，或有兩本同名。請先用 list_books 查看，再用它的 id 指定。"),
    }
}

/// 沒有使用中的連結，卻還是不能加的原因。
async fn in_the_way(db: &mut PgConnection, tool: &Tool, key: &str) -> Result<Option<String>, Stop> {
    let mut sql = mine(&format!("{LINK} JOIN linkbooks_linkpreviousurl old ON old.item_id = l.id"), tool);
    sql.push(" AND old.url_key = ").push_bind(key.to_string()).push(" ORDER BY old.used_until DESC, old.id DESC LIMIT 1");
    let earlier: Option<Link> = sql.build_query_as().fetch_optional(&mut *db).await?;
    if let Some(item) = earlier {
        return Ok(Some(format!("這是「{}」以前的網址，現在用的是 {}", item.title, item.url)));
    }
    let sql = format!("{LINK} WHERE l.url_key = $1 AND {REMOVED} ORDER BY l.deleted_at DESC LIMIT 1");
    let removed: Option<Link> = sqlx::query_as(AssertSqlSafe(sql)).bind(key).fetch_optional(&mut *db).await?;
    let Some(removed) = removed else { return Ok(None) };
    let is_open = books_of(db, tool).await?.iter().any(|(id, _)| *id == removed.document_id);
    let is_own = removed.connection_id == Some(tool.id) && is_open;
    Ok(Some(if is_own { "這個連結剛在網站上移除。要留著它，請到網站復原。" } else { TAKEN }.into()))
}

async fn lock_book(db: &mut PgConnection, book: Uuid) -> Result<String, Stop> {
    match linkbooks::lock_books(db, &[book]).await {
        Ok(mut found) => Ok(found.remove(&book).unwrap_or_default()),
        Err(Error::NoPage) => refuse("這本連結本現在不能使用。"),
        Err(error) => Err(error.into()),
    }
}

/// 書裡看得到的這個分組，傳回它原本的寫法。
async fn shown_group(db: &mut PgConnection, book: Uuid, wanted: &str) -> sqlx::Result<Option<String>> {
    let is_same = |name: &String| name.to_uppercase() == wanted.to_uppercase();
    Ok(linkbooks::groups_of(db, &[book]).await?.into_iter().map(|(_, _, name)| name).find(is_same))
}

/// `Ok(None)` 是剛好有人加了同一個網址，要重新看一次。
async fn add(db: &mut PgConnection, tool: &Tool, given: &Given, at: DateTime<Utc>, when: DateTime<Utc>) -> Result<Option<String>, Stop> {
    let book = choose_book(db, tool, &given.book).await?;
    let book_title = lock_book(db, book).await?;
    linkbooks::purge(db).await?;
    linkbooks::check_room(db, book, 1).await?;
    let wanted = linkbooks::clean(&given.group);
    let is_new = !wanted.is_empty() && shown_group(db, book, &wanted).await?.is_none();
    let new = New {
        url: given.url.clone(),
        title: given.title.clone(),
        purpose: given.purpose.clone().unwrap_or_default(),
        group: wanted.clone(),
        connection: Some((tool.id, when)),
        ..New::default()
    };
    // 連結沒有存成時，為它新增的分組也要消失。
    let mut attempt = db.begin().await?;
    match linkbooks::insert(&mut attempt, tool.user_id, book, &new, at).await {
        Ok(_) => attempt.commit().await?,
        Err(Problem::Twice(_)) => {
            attempt.rollback().await?;
            return Ok(None);
        }
        Err(problem) => return Err(Error::from(problem).into()),
    }
    linkbooks::touch(db, &[book]).await?;
    let note = match is_new {
        true => format!("（新增了「{}」分組）", shown_group(db, book, &wanted).await?.unwrap_or(wanted)),
        false => String::new(),
    };
    Ok(Some(format!("已存進「{book_title}」：{}{note}", linkbooks::clean(&given.title))))
}

/// 只改沒有人在網站上改過的部分。
async fn update(db: &mut PgConnection, tool: &Tool, mut item: Link, given: &Given, when: DateTime<Utc>) -> Said {
    let is_taken_over = item.connection_id.is_none();
    item.connection_id = Some(tool.id);
    let title = linkbooks::title_of(&given.title)?;
    let purpose = given.purpose.as_deref().map(linkbooks::clean);
    // 手動貼上的連結沒有工具寫的字，全部都是人寫的。
    let is_ours = !item.sent_title.is_empty();
    let (mut kept, mut is_changed) = (Vec::new(), false);
    let fields =
        [("標題", Some(title), &mut item.title, &mut item.sent_title), ("用途", purpose, &mut item.purpose, &mut item.sent_purpose)];
    for (label, value, current, sent) in fields {
        let Some(value) = value.filter(|value| value != current) else { continue };
        if is_ours && current == sent {
            *current = value.clone();
            *sent = value;
            is_changed = true;
        } else {
            kept.push(label);
        }
    }
    // 還沒有分組的放進指定的分組；已經有分組的留在原位。
    let (wanted, mut place) = (linkbooks::clean(&given.group), String::new());
    match item.group_name.as_deref() {
        _ if wanted.is_empty() => {}
        None => {
            let book = item.document_id;
            let is_new = shown_group(db, book, &wanted).await?.is_none();
            item.group_id = linkbooks::group_named(db, book, &wanted).await?;
            is_changed = true;
            let sql = "SELECT name FROM linkbooks_linkgroup WHERE id = $1";
            let name: String = sqlx::query_scalar(sql).bind(item.group_id).fetch_one(&mut *db).await?;
            place = if is_new { format!("；新增了「{name}」分組並放進去") } else { format!("；放進「{name}」分組") };
        }
        Some(name) if text::fold(name) != text::fold(&wanted) => place = format!("；它已經在「{name}」分組，沒有移動"),
        Some(_) => {}
    }
    item.content_updated_at = item.content_updated_at.max(when);
    item.revision += i32::from(is_changed);
    linkbooks::save(db, &item).await?;
    linkbooks::touch(db, &[item.document_id]).await?;
    let mut said = format!("已更新「{}」，沒有多存一個{place}", item.title);
    if is_taken_over {
        said += "；之後由這個連線更新";
    }
    if !kept.is_empty() {
        said += &format!("。{}在網站上改過，保留網站上的", kept.join("和"));
    }
    if item.status != "active" {
        said += &format!("。它在網站上標示為「{}」", item.status_label());
    }
    Ok(said)
}

/// 加入網址，或更新已經有的連結；再做一次不會有其他改變。
pub async fn register(db: &mut PgConnection, tool: &Tool, given: &Given) -> Said {
    let tool = hold(db, tool).await?;
    let key = addresses::key_of(&linkbooks::address(&given.url)?);
    let at = now();
    linkbooks::title_of(&given.title)?;
    let when = given.updated_at.unwrap_or(at).min(at);
    // 在查看和鎖住之間，可能有人加入、搬走或移除同一個網址。
    for _ in 0..3 {
        let sql = format!("{LINK} WHERE l.url_key = $1 AND {ACTIVE}");
        let found: Option<Link> = sqlx::query_as(AssertSqlSafe(sql)).bind(&key).fetch_optional(&mut *db).await?;
        let Some(item) = found else {
            if let Some(reason) = in_the_way(db, &tool, &key).await? {
                return refuse(reason);
            }
            match add(db, &tool, given, at, when).await? {
                Some(said) => return Ok(said),
                None => continue,
            }
        };
        let is_open = books_of(db, &tool).await?.iter().any(|(id, _)| *id == item.document_id);
        if !is_open || item.connection_id.is_some_and(|owner| owner != tool.id) {
            return refuse(TAKEN);
        }
        lock_book(db, item.document_id).await?;
        let sql = format!("{LINK} WHERE l.id = $1 AND l.url_key = $2 AND l.document_id = $3 AND {ACTIVE} FOR UPDATE OF l");
        let again: Option<Link> =
            sqlx::query_as(AssertSqlSafe(sql)).bind(item.id).bind(&key).bind(item.document_id).fetch_optional(&mut *db).await?;
        if let Some(again) = again.filter(|again| again.connection_id == item.connection_id) {
            return update(db, &tool, again, given, when).await;
        }
    }
    refuse("這個網址同時有別的變動，請再試一次。")
}

async fn change(db: &mut PgConnection, tool: &Tool, item: &Link, data: Change) -> Result<Link, Stop> {
    let data = Change { revision: Some(item.revision.into()), ..data };
    match linkbooks::change(db, tool.user_id, item.id, data).await {
        Ok(()) => Ok(Link::by_id(db, item.id).await?),
        Err(Problem::Twice(_)) => refuse("新網址已經存過，所以沒有更換。"),
        Err(Problem::Changed(_) | Problem::Other(Error::NoPage | Error::Missing(_))) => refuse(BUSY),
        Err(Problem::Other(error)) => Err(error.into()),
    }
}

pub async fn replace(db: &mut PgConnection, tool: &Tool, old: &str, new: &str) -> Said {
    let tool = hold(db, tool).await?;
    let new_key = addresses::key_of(&linkbooks::address(new)?);
    if let Some(item) = own_item(db, &tool, old).await? {
        let item = change(db, &tool, &item, Change { url: Some(new.into()), ..Change::default() }).await?;
        return Ok(format!("「{}」已換成新網址，舊網址留在紀錄裡", item.title));
    }
    // 上一次的回答可能在路上不見了。
    let old_key = addresses::key_of(&linkbooks::address(old)?);
    let mut sql = mine(LINK, &tool);
    sql.push(" AND l.url_key = ").push_bind(new_key);
    sql.push(" AND EXISTS (SELECT 1 FROM linkbooks_linkpreviousurl p WHERE p.item_id = l.id AND p.url_key = ").push_bind(old_key).push(")");
    let done: Option<Link> = sql.build_query_as().fetch_optional(db).await?;
    done.map_or_else(|| refuse(NOT_MINE), |item| Ok(format!("「{}」已經是新網址", item.title)))
}

pub async fn set_status(db: &mut PgConnection, tool: &Tool, url: &str, status: &str) -> Said {
    let tool = hold(db, tool).await?;
    let Some(item) = own_item(db, &tool, url).await? else { return refuse(NOT_MINE) };
    let item = change(db, &tool, &item, Change { status: Some(status.into()), ..Change::default() }).await?;
    Ok(format!("「{}」已標示為「{}」", item.title, item.status_label()))
}
