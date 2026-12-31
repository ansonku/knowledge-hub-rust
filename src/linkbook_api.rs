//! 連結本的 API。只有管理員；對其他人，以及開關關閉時，連結本都不存在。對應 linkbooks/api.py。

use std::collections::HashMap;

use axum::{
    extract::{Request, State},
    http::{Method, StatusCode},
};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Postgres, QueryBuilder};
use uuid::Uuid;

use crate::{
    App,
    collections::Collections,
    documents::{self, created},
    input::{self, Fields, Input, Text},
    linkbooks::{self, ACTIVE, BOOK, Change, LINK, Link, MAX_IMPORT, MAX_ITEMS, New, REMOVED, Row, STATUSES},
    mistakes::Switch,
    publication::like,
    text, versions,
    visit::Visit,
    web::{self, Answer, Error, Id},
};

const SEARCH_LIMIT: i64 = 20;
const SWITCH: Switch = Switch { table: "linkbooks_linksettings", action: "linkbook_settings_updated", name: "linkbooks" };

pub async fn is_enabled(app: &App) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM linkbooks_linksettings WHERE id = 1 AND enabled)").fetch_one(&app.pool).await
}

pub async fn require_enabled(app: &App) -> Result<(), Error> {
    if is_enabled(app).await? { Ok(()) } else { Err(Error::NoPage) }
}

/// 沒有填時是 None；`blank` 是可以填空字串。
fn optional(fields: &mut Fields, name: &str, most: usize, blank: bool) -> Option<String> {
    fields.text(name, Text { most, required: false, blank, trim: true })
}

fn needed(fields: &mut Fields, name: &str, most: usize, blank: bool) -> String {
    fields.text(name, Text { most, required: true, blank, trim: true }).unwrap_or_default()
}

fn status(fields: &mut Fields) -> Option<String> {
    fields.choice("status", &STATUSES.map(|(value, _)| value), false, false)
}

async fn answer(app: &App, id: Uuid) -> Result<Value, Error> {
    Ok(Link::by_id(&mut *app.pool.acquire().await?, id).await?.payload())
}

// ---- 書 ------------------------------------------------------------------------------------

pub async fn overview(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    if visit.is_post() {
        require_enabled(&app).await?;
        let user = visit.member()?;
        let changes = documents::read_new(&app, request).await?;
        let id = versions::create_markdown(&app, &user, changes, "links").await?;
        return created(documents::payload(&app, &user, id).await?);
    }
    web::ok(json!({
        "enabled": is_enabled(&app).await?,
        "statuses": STATUSES.map(|(value, label)| json!({ "value": value, "label": label })),
        "max_items": MAX_ITEMS, "max_import": MAX_IMPORT,
    }))
}

/// 每一本和它的分組：連結可以搬去哪裡。
pub async fn shelf(State(app): State<App>) -> Answer {
    require_enabled(&app).await?;
    let sql = format!("SELECT d.id, d.title FROM documents_document d WHERE {BOOK} ORDER BY d.title, d.id");
    let books: Vec<(Uuid, String)> = sqlx::query_as(AssertSqlSafe(sql)).fetch_all(&app.pool).await?;
    let ids: Vec<Uuid> = books.iter().map(|(id, _)| *id).collect();
    let mut groups: HashMap<Uuid, Vec<String>> = HashMap::new();
    for (_, book, name) in linkbooks::groups_of(&mut *app.pool.acquire().await?, &ids).await? {
        groups.entry(book).or_default().push(name);
    }
    let show = |(id, title)| json!({ "id": id, "title": title, "groups": groups.get(&id).cloned().unwrap_or_default() });
    web::ok(json!({ "books": books.into_iter().map(show).collect::<Vec<_>>() }))
}

async fn group_rows(app: &App, book: Uuid) -> Result<Value, Error> {
    let groups = linkbooks::groups_of(&mut *app.pool.acquire().await?, &[book]).await?;
    Ok(groups.into_iter().map(|(id, _, name)| json!({ "id": id, "name": name })).collect())
}

pub async fn book(State(app): State<App>, visit: Visit, Id(id): Id) -> Answer {
    documents::require(&app.pool, BOOK, id).await?;
    let links = async |which: &str, order: &str| -> sqlx::Result<Vec<Link>> {
        let sql = format!("{LINK} WHERE l.document_id = $1 AND {which} ORDER BY {order}, l.id");
        sqlx::query_as(AssertSqlSafe(sql)).bind(id).fetch_all(&app.pool).await
    };
    let (items, removed) = (links(ACTIVE, "l.content_updated_at DESC").await?, links(REMOVED, "l.deleted_at DESC").await?);
    web::ok(json!({
        "document": documents::payload(&app, &*visit.member()?, id).await?, "groups": group_rows(&app, id).await?,
        "items": items.iter().map(Link::payload).collect::<Vec<_>>(), "removed": removed.iter().map(Link::with_until).collect::<Vec<_>>(),
    }))
}

pub async fn groups(State(app): State<App>, Id(id): Id, request: Request) -> Answer {
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let rows = fields.each("groups", true, 0, MAX_ITEMS, |value| {
        input::row(value, |fields| (fields.id("id", true).unwrap_or_default(), needed(fields, "name", 40, false)))
    });
    fields.done()?;
    let mut db = app.pool.begin().await?;
    linkbooks::arrange_groups(&mut db, id, &rows.unwrap_or_default()).await?;
    db.commit().await?;
    web::ok(json!({ "groups": group_rows(&app, id).await? }))
}

// ---- 連結 ----------------------------------------------------------------------------------

pub async fn new_item(State(app): State<App>, visit: Visit, Id(book): Id, request: Request) -> Answer {
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let new = New {
        url: needed(&mut fields, "url", 4000, false),
        title: needed(&mut fields, "title", 240, false),
        purpose: optional(&mut fields, "purpose", 300, true).unwrap_or_default(),
        group: optional(&mut fields, "group", 40, true).unwrap_or_default(),
        status: status(&mut fields),
        starred: fields.flag("starred", false).unwrap_or(false),
        connection: None,
    };
    fields.done()?;
    let mut db = app.pool.begin().await?;
    let id = linkbooks::add(&mut db, visit.member()?.id, book, &new).await.map_err(Error::from)?;
    db.commit().await?;
    created(answer(&app, id).await?)
}

pub async fn check(State(app): State<App>, Id(book): Id, request: Request) -> Answer {
    documents::require(&app.pool, BOOK, book).await?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let urls = fields.each("urls", true, 1, MAX_IMPORT, |value| {
        input::one(value, |fields, name| fields.text(name, Text { most: 4000, required: true, blank: true, trim: true }))
    });
    fields.done()?;
    let results = linkbooks::check(&mut *app.pool.acquire().await?, &urls.unwrap_or_default()).await?;
    web::ok(json!({ "results": results }))
}

pub async fn import(State(app): State<App>, visit: Visit, Id(book): Id, request: Request) -> Answer {
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let rows = fields.each("items", true, 1, MAX_IMPORT, |value| {
        input::row(value, |fields| New {
            url: needed(fields, "url", 4000, true),
            title: needed(fields, "title", 240, true),
            purpose: optional(fields, "purpose", 300, true).unwrap_or_default(),
            group: optional(fields, "group", 40, true).unwrap_or_default(),
            starred: fields.flag("starred", false).unwrap_or(false),
            ..New::default()
        })
    });
    fields.done()?;
    let rows = rows.unwrap_or_default();
    let mut db = app.pool.begin().await?;
    linkbooks::import(&mut db, visit.member()?.id, book, &rows).await?;
    db.commit().await?;
    created(json!({ "count": rows.len() }))
}

pub async fn change_many(State(app): State<App>, request: Request) -> Answer {
    require_enabled(&app).await?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let rows = fields.each("items", true, 1, MAX_ITEMS, |value| {
        input::row(value, |fields| Row {
            id: fields.id("id", true).unwrap_or_default(),
            group: optional(fields, "group", 40, true),
            status: status(fields),
            document: fields.id("document", false),
        })
    });
    let order = fields.each("order", false, 0, MAX_ITEMS, |value| {
        input::one(value, |fields, name| fields.text(name, Text { most: 40, ..Text::required() }))
    });
    fields.done()?;
    let mut db = app.pool.begin().await?;
    let count = linkbooks::change_many(&mut db, &rows.unwrap_or_default(), &order.unwrap_or_default()).await?;
    db.commit().await?;
    web::ok(json!({ "count": count }))
}

async fn ids(app: &App, request: Request) -> Result<Vec<Uuid>, Error> {
    require_enabled(app).await?;
    let input = Input::read(app, request).await?;
    let mut fields = input.fields();
    let ids = fields.ids("ids", Some("Ensure this field has at least 1 elements."), 2 * MAX_ITEMS);
    fields.done()?;
    Ok(ids.unwrap_or_default())
}

pub async fn remove_many(State(app): State<App>, request: Request) -> Answer {
    let ids = ids(&app, request).await?;
    let mut db = app.pool.begin().await?;
    let count = linkbooks::remove_many(&mut db, &ids).await?;
    db.commit().await?;
    web::ok(json!({ "count": count }))
}

pub async fn restore_many(State(app): State<App>, request: Request) -> Answer {
    let ids = ids(&app, request).await?;
    let mut db = app.pool.begin().await?;
    let (count, skipped) = linkbooks::restore_many(&mut db, &ids).await?;
    db.commit().await?;
    web::ok(json!({ "count": count, "skipped": skipped }))
}

pub async fn item(State(app): State<App>, visit: Visit, Id(id): Id, request: Request) -> Answer {
    if visit.method == Method::GET {
        return web::ok(Link::find(&mut *app.pool.acquire().await?, id, ACTIVE, false).await?.payload());
    }
    let mut db = app.pool.begin().await?;
    if visit.method == Method::DELETE {
        linkbooks::remove(&mut db, id).await?;
        db.commit().await?;
        return Ok(web::empty(StatusCode::NO_CONTENT));
    }
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let change = Change {
        url: optional(&mut fields, "url", 4000, false),
        title: optional(&mut fields, "title", 240, false),
        purpose: optional(&mut fields, "purpose", 300, true),
        group: optional(&mut fields, "group", 40, true),
        status: status(&mut fields),
        starred: fields.flag("starred", false),
        document: fields.id("document", false),
        connection: fields.id_or_null("connection", false),
        revision: if fields.has("revision") { fields.number("revision", Some((0, i64::MAX)), false) } else { None },
    };
    fields.done()?;
    linkbooks::change(&mut db, visit.member()?.id, id, change).await.map_err(Error::from)?;
    db.commit().await?;
    web::ok(answer(&app, id).await?)
}

pub async fn restore(State(app): State<App>, Id(id): Id) -> Answer {
    let mut db = app.pool.begin().await?;
    linkbooks::restore(&mut db, id).await.map_err(Error::from)?;
    db.commit().await?;
    web::ok(answer(&app, id).await?)
}

/// 每個詞都要符合。使用中的在前，再依標題 8 分、用途 3 分、網址 1 分排序。
pub async fn search(State(app): State<App>, visit: Visit) -> Answer {
    require_enabled(&app).await?;
    let query = visit.query();
    let words = input::alone(query.text("q"), |fields, name| fields.text(name, Text { most: 240, blank: true, ..Text::required() }))?;
    let terms = text::terms_of(&words);
    if terms.is_empty() {
        return web::ok(json!({ "count": 0, "results": [] }));
    }
    let categories = match query.text("category") {
        "" => None,
        "uncategorized" => Some(Vec::new()),
        category => {
            let id = input::alone(category, |fields, name| fields.id(name, true))?;
            Some(Collections::load(&app.pool).await?.subtree(id))
        }
    };
    let filter = |sql: &mut QueryBuilder<Postgres>| {
        sql.push(" WHERE ").push(ACTIVE).push(" AND ").push(BOOK);
        match &categories {
            Some(ids) if ids.is_empty() => drop(sql.push(" AND d.category_id IS NULL")),
            Some(ids) => drop(sql.push(" AND d.category_id = ANY(").push_bind(ids.clone()).push(")")),
            None => {}
        }
        for term in &terms {
            for (at, place) in ["l.title", "l.purpose", "l.url", "d.title"].iter().enumerate() {
                sql.push(if at == 0 { " AND (" } else { " OR " });
                sql.push("upper(").push(place).push(") LIKE upper(").push_bind(like(term)).push(")");
            }
            sql.push(")");
        }
    };
    let mut sql = QueryBuilder::new("SELECT count(*) FROM linkbooks_linkitem l JOIN documents_document d ON d.id = l.document_id");
    filter(&mut sql);
    let count: i64 = sql.build_query_scalar().fetch_one(&app.pool).await?;
    let mut sql = QueryBuilder::new(LINK);
    filter(&mut sql);
    sql.push(" ORDER BY (l.status = 'active') DESC, (0");
    for term in &terms {
        for (place, points) in [("l.title", "8"), ("l.purpose", "3"), ("l.url", "1")] {
            sql.push(" + CASE WHEN upper(").push(place).push(") LIKE upper(").push_bind(like(term));
            sql.push(") THEN ").push(points).push(" ELSE 0 END");
        }
    }
    sql.push(") DESC, l.content_updated_at DESC, l.id LIMIT ").push_bind(SEARCH_LIMIT);
    let found: Vec<Link> = sql.build_query_as().fetch_all(&app.pool).await?;
    web::ok(json!({ "count": count, "results": found.iter().map(Link::with_book).collect::<Vec<_>>() }))
}

pub async fn settings(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    SWITCH.handle(&app, &visit, request).await
}
