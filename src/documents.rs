//! 文件：列表與搜尋、內容、設定、收藏、最近看過、動態、批次修改。

use std::collections::HashMap;

use axum::{
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, FromRow, PgConnection, PgPool, Postgres, QueryBuilder, types::Json};
use uuid::Uuid;

use crate::{
    App,
    activity::{self, Snapshot},
    clipper,
    collections::Collections,
    covers, files,
    input::{self, Input, Table, Text},
    publication::like,
    publishing,
    site::Site,
    text::{self, Labels},
    users::{Role, User},
    versions,
    visit::Visit,
    web::{self, Answer, Error, Id},
};

pub const PAGE_SIZE: i64 = 25;
const RECENT_LIMIT: i64 = 50;
const BULK_LIMIT: usize = 100;

// ---- 看得到哪些文件 ------------------------------------------------------------------------

/// 沒有說是誰在看時：錯題本要網站開啟才有，連結本一律沒有。`d` 是 documents_document。
pub const VISIBLE: &str = " (d.presentation <> 'mistakes' OR EXISTS (SELECT 1 FROM mistakes_mistakesettings WHERE id = 1 AND enabled))
    AND d.presentation <> 'links' ";
/// 管理員另外看得到連結本，也要網站開啟。
const VISIBLE_TO_ADMIN: &str = " (d.presentation <> 'mistakes' OR EXISTS (SELECT 1 FROM mistakes_mistakesettings WHERE id = 1 AND enabled))
    AND (d.presentation <> 'links' OR EXISTS (SELECT 1 FROM linkbooks_linksettings WHERE id = 1 AND enabled)) ";

pub async fn visible_to(pool: &PgPool, user: &User) -> sqlx::Result<&'static str> {
    Ok(if user.acts_as_admin(pool).await? { VISIBLE_TO_ADMIN } else { VISIBLE })
}

/// 回收桶不看開關，只看是不是管理員。
pub async fn allowed_to(pool: &PgPool, user: &User) -> sqlx::Result<&'static str> {
    Ok(if user.acts_as_admin(pool).await? { " true " } else { " d.presentation <> 'links' " })
}

pub fn require_editor(user: &User) -> Result<(), Error> {
    if user.role == Role::Viewer { Err(Error::Forbidden) } else { Ok(()) }
}

/// 不在回收桶裡、這個人看得到的文件，否則 404。
pub async fn require(pool: &PgPool, visible: &str, id: Uuid) -> Result<(), Error> {
    let sql = format!("SELECT EXISTS (SELECT 1 FROM documents_document d WHERE d.id = $1 AND NOT d.is_trashed AND {visible})");
    let found: bool = sqlx::query_scalar(AssertSqlSafe(sql)).bind(id).fetch_one(pool).await?;
    if found { Ok(()) } else { Err(Error::Missing("Document")) }
}

/// 同上，並鎖住它直到交易結束。
pub async fn lock(db: &mut PgConnection, visible: &str, id: Uuid) -> Result<(), Error> {
    let sql = format!("SELECT d.id FROM documents_document d WHERE d.id = $1 AND NOT d.is_trashed AND {visible} FOR UPDATE");
    let found: Option<Uuid> = sqlx::query_scalar(AssertSqlSafe(sql)).bind(id).fetch_optional(db).await?;
    found.map(drop).ok_or(Error::Missing("Document"))
}

// ---- 回應的內容 ----------------------------------------------------------------------------

/// 一份文件和它目前的版本。`$1` 是正在看的人。
const COLUMNS: &str =
    "SELECT d.id, d.title, d.format, d.category_id, c.name AS category_name, d.updated_at, d.presentation, d.gallery_layout,
    d.cover_image_id, i.width AS cover_width, i.height AS cover_height, d.cover_crop, d.html_mode, d.comments_enabled,
    d.current_version_id, v.number, v.filename, v.sha256, v.size, v.page_count, v.note, v.created_at, v.source, v.created_by_id, v.restored_from_id,
    v.restored_from_number, coalesce(nullif(u.display_name, ''), u.username) AS author,
    (SELECT coalesce(json_agg(json_build_object('id', t.id, 'name', t.name) ORDER BY t.name, t.id), '[]')
     FROM documents_document_tags dt JOIN documents_tag t ON t.id = dt.tag_id WHERE dt.document_id = d.id) AS tags,
    (SELECT pv.number FROM documents_articlepublication p JOIN documents_version pv ON pv.id = p.version_id
     WHERE p.document_id = d.id) AS published_version,
    EXISTS (SELECT 1 FROM documents_favorite f WHERE f.document_id = d.id AND f.user_id = $1) AS is_favorite";
const FROM: &str = " FROM documents_document d LEFT JOIN documents_category c ON c.id = d.category_id
    LEFT JOIN documents_version v ON v.id = d.current_version_id LEFT JOIN documents_documentimage i ON i.id = d.cover_image_id
    LEFT JOIN users_user u ON u.id = v.created_by_id";

#[derive(FromRow)]
pub struct Row {
    pub id: Uuid,
    title: String,
    format: String,
    category_id: Option<Uuid>,
    category_name: Option<String>,
    updated_at: DateTime<Utc>,
    presentation: String,
    gallery_layout: String,
    cover_image_id: Option<Uuid>,
    cover_width: Option<i32>,
    cover_height: Option<i32>,
    cover_crop: Option<Json<Value>>,
    html_mode: String,
    comments_enabled: bool,
    current_version_id: Option<Uuid>,
    #[sqlx(flatten)]
    version: versions::Optional,
    tags: Json<Value>,
    published_version: Option<i32>,
    is_favorite: bool,
}

impl Row {
    async fn find(pool: &PgPool, viewer: Uuid, id: Uuid) -> sqlx::Result<Option<Row>> {
        sqlx::query_as(AssertSqlSafe(format!("{COLUMNS}{FROM} WHERE d.id = $2"))).bind(viewer).bind(id).fetch_optional(pool).await
    }

    fn payload(&self, app: &App, site: &Site) -> Value {
        let cover = self.cover_image_id.map(|id| {
            let size = (self.cover_width.unwrap_or(0).into(), self.cover_height.unwrap_or(0).into());
            let ratio = site.cover_ratio.as_str();
            let crop = self.cover_crop.as_ref().map(|crop| &crop.0).filter(|crop| crop.as_object().is_some_and(|crop| !crop.is_empty()));
            let part = crop.map(|crop| covers::placed(crop, size, ratio));
            json!({
                "id": id, "url": format!("/api/images/{id}/"), "thumb": format!("/api/images/{id}/thumb/"), "width": size.0, "height": size.1,
                "crop": part.map(|(x, y, width)| json!({ "x": x, "y": y, "width": width })),
                "cropped": part.map(|part| covers::crop_url(id, part, ratio)),
            })
        });
        json!({
            "id": self.id, "title": self.title, "format": self.format, "category": self.category_id, "category_name": self.category_name,
            "tags": self.tags.0, "current_version": self.current_version_id.and_then(|id| self.version.payload(app, id)),
            "updated_at": web::local_time(app, self.updated_at), "presentation": self.presentation, "gallery_layout": self.gallery_layout,
            "cover_image": cover, "html_mode": self.html_mode, "comments_enabled": self.comments_enabled,
        })
    }

    fn list_payload(&self, app: &App, site: &Site) -> Value {
        let mut body = self.payload(app, site);
        body["is_public"] = json!(self.published_version.is_some());
        body["is_favorite"] = json!(self.is_favorite);
        body["published_version"] = json!(self.published_version);
        body
    }
}

/// 改完之後回給畫面的內容。
pub async fn payload(app: &App, viewer: &User, id: Uuid) -> Result<Value, Error> {
    let site = Site::current(&app.pool).await?;
    let row = Row::find(&app.pool, viewer.id, id).await?.ok_or(Error::Missing("Document"))?;
    Ok(row.payload(app, &site))
}

pub fn created(body: Value) -> Answer {
    let mut response = web::ok(body)?;
    *response.status_mut() = StatusCode::CREATED;
    Ok(response)
}

// ---- 列表與搜尋 ----------------------------------------------------------------------------

/// 每個詞都要符合：標題、集合、標籤、內文、錯題筆記，或全文檢索。表格別名是 d、c、v。
pub fn push_search(sql: &mut QueryBuilder<Postgres>, terms: &[String]) {
    for term in terms {
        sql.push(" AND (upper(d.title) LIKE upper(").push_bind(like(term));
        sql.push(") OR upper(c.name) LIKE upper(").push_bind(like(term));
        sql.push(") OR ");
        push_written(sql, term);
        sql.push(" OR ");
        push_tagged(sql, term);
        sql.push(" OR ");
        push_noted(sql, term);
        sql.push(
            " OR to_tsvector('simple'::regconfig, coalesce(d.title, '') || ' ' || coalesce(c.name, '') || ' ' ||
             left(coalesce(v.search_text, ''), 120000)) @@ plainto_tsquery('simple'::regconfig, ",
        );
        sql.push_bind(term.clone()).push("))");
    }
}

/// 內文裡有這個詞；PDF 另外找底線變成空格的寫法。
fn push_written(sql: &mut QueryBuilder<Postgres>, term: &str) {
    sql.push("upper(v.search_text) LIKE upper(").push_bind(like(term)).push(")");
    for drawn in &text::pdf_spellings(term)[1..] {
        sql.push(" OR (d.format = 'pdf' AND upper(v.search_text) LIKE upper(").push_bind(like(drawn)).push("))");
    }
}

fn push_tagged(sql: &mut QueryBuilder<Postgres>, term: &str) {
    sql.push(
        "EXISTS (SELECT 1 FROM documents_document_tags dt JOIN documents_tag t ON t.id = dt.tag_id
         WHERE dt.document_id = d.id AND upper(t.name) LIKE upper(",
    );
    sql.push_bind(like(term)).push("))");
}

fn push_noted(sql: &mut QueryBuilder<Postgres>, term: &str) {
    sql.push(
        "EXISTS (SELECT 1 FROM mistakes_mistakeitem m WHERE m.document_id = d.id AND m.deleted_at IS NULL AND upper(m.note) LIKE upper(",
    );
    sql.push_bind(like(term)).push("))");
}

/// 最相關的在前：標題 8 分、集合或標籤 3 分、內文或筆記 1 分。
pub fn push_relevance(sql: &mut QueryBuilder<Postgres>, terms: &[String]) {
    for (at, term) in terms.iter().enumerate() {
        sql.push(if at > 0 { " + " } else { "" });
        sql.push("CASE WHEN upper(d.title) LIKE upper(").push_bind(like(term)).push(") THEN 8 ELSE 0 END");
        sql.push(" + CASE WHEN upper(c.name) LIKE upper(").push_bind(like(term)).push(") OR ");
        push_tagged(sql, term);
        sql.push(" THEN 3 ELSE 0 END + CASE WHEN ");
        push_written(sql, term);
        sql.push(" OR ");
        push_noted(sql, term);
        sql.push(" THEN 1 ELSE 0 END");
    }
}

#[derive(FromRow)]
struct Found {
    id: Uuid,
    title: String,
    format: String,
    category_name: Option<String>,
    body: String,
    presentation: String,
    current_version_id: Option<Uuid>,
    tags: Vec<String>,
}

/// 每一筆搜尋結果符合了哪裡。
pub async fn matches(pool: &PgPool, ids: &[Uuid], terms: &[String]) -> sqlx::Result<HashMap<Uuid, Value>> {
    if terms.is_empty() || ids.is_empty() {
        return Ok(HashMap::new());
    }
    // 錯題本的內文是每一題的筆記。
    let rows: Vec<Found> = sqlx::query_as(
        "SELECT d.id, d.title, d.format, c.name AS category_name, d.presentation, d.current_version_id,
            CASE WHEN d.format = 'pdf' THEN '' WHEN d.presentation = 'mistakes' THEN left(coalesce((SELECT string_agg(m.note, ' ' ORDER BY m.position, m.created_at, m.id)
                    FROM mistakes_mistakeitem m WHERE m.document_id = d.id AND m.deleted_at IS NULL AND m.note <> ''), ''), 200000)
                 ELSE left(coalesce(v.search_text, ''), 200000) END AS body,
            ARRAY(SELECT t.name FROM documents_document_tags dt JOIN documents_tag t ON t.id = dt.tag_id WHERE dt.document_id = d.id) AS tags
         FROM documents_document d LEFT JOIN documents_category c ON c.id = d.category_id
         LEFT JOIN documents_version v ON v.id = d.current_version_id WHERE d.id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(pool)
    .await?;
    let mut found = HashMap::new();
    for row in rows {
        let labels = Labels { collection: row.category_name.as_deref().unwrap_or(""), tags: &row.tags };
        let details = if row.format == "pdf" {
            // 符合處可能在第 2,000 頁，所以要整份文字，有好幾百萬字；一次只處理一份。
            let body = whole_text(pool, row.current_version_id).await?;
            tokio::task::block_in_place(|| text::pdf_details(terms, &row.title, labels, &body))
        } else {
            let format = if row.presentation == "mistakes" { "text" } else { &row.format };
            text::match_details(terms, &row.title, labels, &row.body, format)
        };
        found.insert(row.id, details);
    }
    Ok(found)
}

async fn whole_text(pool: &PgPool, version: Option<Uuid>) -> sqlx::Result<String> {
    let sql = "SELECT coalesce(search_text, '') FROM documents_version WHERE id = $1";
    Ok(sqlx::query_scalar(sql).bind(version).fetch_optional(pool).await?.unwrap_or_default())
}

/// 一份 PDF 裡符合搜尋的每一頁；搜尋結果只顯示最符合的。
pub async fn matching_pages(State(app): State<App>, visit: Visit, Id(id): Id) -> Answer {
    let (pool, query) = (&app.pool, visit.query());
    let visible = visible_to(pool, &*visit.member()?).await?;
    let sql = format!(
        "SELECT d.current_version_id FROM documents_document d WHERE d.id = $1 AND d.format = 'pdf' AND NOT d.is_trashed AND {visible}"
    );
    let found: Option<Option<Uuid>> = sqlx::query_scalar(AssertSqlSafe(sql)).bind(id).fetch_optional(pool).await?;
    let version = found.ok_or(Error::Missing("Document"))?;
    let keywords = input::alone(query.text("q"), |f, name| f.text(name, Text { most: 240, ..Text::required() }))?;
    let page = input::page(&query, 1_000_000)?;
    let body = whole_text(pool, version).await?;
    web::ok(tokio::task::block_in_place(|| text::pdf_pages(&body, &text::terms_of(&keywords), page as usize)))
}

pub fn no_match() -> Value {
    json!({ "fields": [], "snippets": [] })
}

/// 每本錯題本有幾題。
pub async fn question_counts(pool: &PgPool, ids: &[Uuid]) -> sqlx::Result<HashMap<Uuid, i64>> {
    let sql =
        "SELECT document_id, count(*) FROM mistakes_mistakeitem WHERE deleted_at IS NULL AND document_id = ANY($1) GROUP BY document_id";
    Ok(sqlx::query_as::<_, (Uuid, i64)>(sql).bind(ids).fetch_all(pool).await?.into_iter().collect())
}

async fn link_counts(pool: &PgPool, ids: &[Uuid]) -> sqlx::Result<HashMap<Uuid, i64>> {
    let sql = "SELECT document_id, count(*) FROM linkbooks_linkitem
               WHERE deleted_at IS NULL AND status = 'active' AND document_id = ANY($1) GROUP BY document_id";
    Ok(sqlx::query_as::<_, (Uuid, i64)>(sql).bind(ids).fetch_all(pool).await?.into_iter().collect())
}

/// 文件的種類和它的條件（documents_document 叫 `d`）。相簿、錯題本和連結本的檔案也是 Markdown；每份文件只屬於一種。
pub const KINDS: [(&str, &str); 6] = [
    ("md", "d.format = 'md' AND d.presentation = 'article'"),
    ("html", "d.format = 'html'"),
    ("pdf", "d.format = 'pdf'"),
    ("gallery", "d.format = 'md' AND d.presentation = 'gallery'"),
    ("mistakes", "d.format = 'md' AND d.presentation = 'mistakes'"),
    ("links", "d.format = 'md' AND d.presentation = 'links'"),
];

struct Filter {
    visible: &'static str,
    terms: Vec<String>,
    /// 空的代表「未分類」。
    categories: Option<Vec<Uuid>>,
    format: Option<String>,
    /// KINDS 裡的條件。
    kind: Option<&'static str>,
    tag: Option<Uuid>,
    visibility: Option<String>,
    favorite_of: Option<Uuid>,
}

impl Filter {
    fn apply(&self, sql: &mut QueryBuilder<Postgres>) {
        sql.push(
            " FROM documents_document d LEFT JOIN documents_category c ON c.id = d.category_id
             LEFT JOIN documents_version v ON v.id = d.current_version_id WHERE NOT d.is_trashed AND ",
        );
        sql.push(self.visible);
        push_search(sql, &self.terms);
        match &self.categories {
            Some(ids) if ids.is_empty() => drop(sql.push(" AND d.category_id IS NULL")),
            Some(ids) => drop(sql.push(" AND d.category_id = ANY(").push_bind(ids.clone()).push(")")),
            None => {}
        }
        if let Some(format) = &self.format {
            sql.push(" AND d.format = ").push_bind(format.clone());
        }
        if let Some(kind) = self.kind {
            sql.push(" AND ").push(kind);
        }
        if let Some(tag) = self.tag {
            sql.push(" AND EXISTS (SELECT 1 FROM documents_document_tags dt WHERE dt.document_id = d.id AND dt.tag_id = ");
            sql.push_bind(tag).push(")");
        }
        let published = "EXISTS (SELECT 1 FROM documents_articlepublication p WHERE p.document_id = d.id)";
        match self.visibility.as_deref() {
            Some("public") => drop(sql.push(" AND ").push(published)),
            Some("private") => drop(sql.push(" AND NOT ").push(published)),
            // 公開的不是最新版本。
            Some(_) => drop(sql.push(
                " AND (SELECT pv.number FROM documents_articlepublication p JOIN documents_version pv ON pv.id = p.version_id
                  WHERE p.document_id = d.id) < v.number",
            )),
            None => {}
        }
        if let Some(user) = self.favorite_of {
            sql.push(" AND EXISTS (SELECT 1 FROM documents_favorite f WHERE f.document_id = d.id AND f.user_id = ")
                .push_bind(user)
                .push(")");
        }
    }
}

/// 照 `ids` 的順序。
async fn rows(pool: &PgPool, viewer: Uuid, ids: &[Uuid]) -> sqlx::Result<Vec<Row>> {
    sqlx::query_as(AssertSqlSafe(format!("{COLUMNS}{FROM} WHERE d.id = ANY($2) ORDER BY array_position($2, d.id)")))
        .bind(viewer)
        .bind(ids)
        .fetch_all(pool)
        .await
}

async fn list(app: &App, visit: &Visit) -> Answer {
    let (pool, user, filters) = (&app.pool, visit.member()?, visit.query());
    let keywords = input::alone(filters.text("q"), |f, name| f.text(name, Text { most: 240, blank: true, ..Text::required() }))?;
    let terms = text::terms_of(&keywords);
    let given = |name: &str| filters.get(name).filter(|value| !value.is_empty());
    let choose = |value: &str, choices: &[&str]| input::alone(value, |f, name| f.choice(name, choices, true, false));
    let id = |value: &str| input::alone(value, |f, name| f.id(name, true));
    let ordering = given("ordering").unwrap_or(if terms.is_empty() { "-updated_at" } else { "relevance" });
    let ordering = choose(ordering, &["-updated_at", "updated_at", "title", "-title", "relevance"])?;
    let categories = match given("category") {
        Some("uncategorized") => Some(Vec::new()),
        Some(category) => {
            let category = id(category)?;
            let scope = choose(filters.get("category_scope").unwrap_or("subtree"), &["subtree", "direct"])?;
            Some(if scope == "direct" { vec![category] } else { Collections::load(pool).await?.subtree(category) })
        }
        None => None,
    };
    let filter = Filter {
        visible: visible_to(pool, &user).await?,
        categories,
        format: given("file_format").map(|value| choose(value, &["html", "md", "pdf"])).transpose()?,
        kind: match given("kind") {
            Some(value) => {
                let chosen = choose(value, &KINDS.map(|kind| kind.0))?;
                KINDS.iter().find(|kind| kind.0 == chosen).map(|kind| kind.1)
            }
            None => None,
        },
        tag: given("tag").map(id).transpose()?,
        visibility: given("visibility").map(|value| choose(value, &["public", "private", "lagging"])).transpose()?,
        favorite_of: matches!(filters.get("favorite"), Some("1" | "true")).then_some(user.id),
        terms,
    };
    let page = input::page(&filters, 1_000_000)?;

    let mut sql = QueryBuilder::new("SELECT count(*)");
    filter.apply(&mut sql);
    let count: i64 = sql.build_query_scalar().fetch_one(pool).await?;
    let mut sql = QueryBuilder::new("SELECT d.id");
    filter.apply(&mut sql);
    sql.push(" ORDER BY ");
    if ordering == "relevance" && !filter.terms.is_empty() {
        push_relevance(&mut sql, &filter.terms);
        sql.push(" DESC, ");
    }
    sql.push(match ordering.as_str() {
        "updated_at" => "d.updated_at, d.id",
        "title" => "d.title, d.id",
        "-title" => "d.title DESC, d.id",
        _ => "d.updated_at DESC, d.id",
    });
    sql.push(" LIMIT ").push_bind(PAGE_SIZE).push(" OFFSET ").push_bind((page - 1) * PAGE_SIZE);
    let ids: Vec<Uuid> = sql.build_query_scalar().fetch_all(pool).await?;

    let site = Site::current(pool).await?;
    let found = rows(pool, user.id, &ids).await?;
    let (questions, links) = (question_counts(pool, &ids).await?, link_counts(pool, &ids).await?);
    let mut matches = matches(pool, &ids, &filter.terms).await?;
    let results = found.iter().map(|row| {
        let mut body = row.list_payload(app, &site);
        match row.presentation.as_str() {
            "mistakes" => body["question_count"] = json!(questions.get(&row.id).unwrap_or(&0)),
            "links" => body["link_count"] = json!(links.get(&row.id).unwrap_or(&0)),
            _ => {}
        }
        if !filter.terms.is_empty() {
            body["matches"] = matches.remove(&row.id).unwrap_or_else(no_match);
        }
        body
    });
    web::ok(json!({
        "count": count, "page": page, "page_size": PAGE_SIZE, "ordering": ordering, "results": results.collect::<Vec<_>>(),
        "limits": site.file_limits(app.config.max_batch),
    }))
}

/// GET：列表。POST：上傳新文件。
pub async fn index(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    if !visit.is_post() {
        return list(&app, &visit).await;
    }
    let user = visit.member()?;
    require_editor(&user)?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let changes = Changes::read(&app.pool, &mut fields, false).await?;
    let upload = versions::UploadForm::read(&input, &mut fields, false);
    fields.done()?;
    let id = versions::add_document(&app, &user, changes, upload, input).await?;
    created(payload(&app, &user, id).await?)
}

/// 在編輯器裡寫的新文件；第一版只有標題。
pub async fn new_markdown(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    let user = visit.member()?;
    require_editor(&user)?;
    let changes = read_new(&app, request).await?;
    let id = versions::create_markdown(&app, &user, changes, "article").await?;
    created(payload(&app, &user, id).await?)
}

/// 新文件的標題、集合和標籤。
pub async fn read_new(app: &App, request: Request) -> Result<Changes, Error> {
    let input = Input::read(app, request).await?;
    let mut fields = input.fields();
    let changes = Changes::read(&app.pool, &mut fields, true).await?;
    fields.done()?;
    Ok(changes)
}

// ---- 一份文件 ------------------------------------------------------------------------------

/// 這位成員現在能不能執行這份 HTML 文件。
pub fn can_run(app: &App, headers: &HeaderMap, site: &Site, format: &str, html_mode: &str) -> bool {
    format == "html" && (is_local(app, headers) || (html_mode == "interactive" && site.html_run_enabled))
}

/// 在這台電腦上開發：設定有開，而且真的是從本機連進來。
fn is_local(app: &App, headers: &HeaderMap) -> bool {
    let is_local_name = |host: &str| {
        let name = match host.rsplit_once(':') {
            Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
            _ => host,
        };
        matches!(name.to_lowercase().as_str(), "localhost" | "127.0.0.1" | "[::1]")
    };
    app.config.local_html_preview
        && app.config.public_origin.strip_prefix("http://").is_some_and(is_local_name)
        && headers.get(header::HOST).and_then(|host| host.to_str().ok()).is_some_and(is_local_name)
        && headers.get("x-forwarded-proto").is_none_or(|value| value != "https")
        && !headers.contains_key("cf-connecting-ip")
}

async fn detail(app: &App, visit: &Visit, id: Uuid, with_state: bool) -> Answer {
    let user = visit.member()?;
    let site = Site::current(&app.pool).await?;
    let row = Row::find(&app.pool, user.id, id).await?.ok_or(Error::Missing("Document"))?;
    let mut body = row.payload(app, &site);
    if with_state {
        body["is_favorite"] = json!(row.is_favorite);
        body["is_public"] = json!(row.published_version.is_some());
        body["published_version"] = json!(row.published_version);
    }
    let comments: Option<bool> =
        sqlx::query_scalar("SELECT enabled FROM comments_commentsettings WHERE id = 1").fetch_optional(&app.pool).await?;
    body["preview_available"] = json!(can_run(app, &visit.headers, &site, &row.format, &row.html_mode));
    body["html_run_site_enabled"] = json!(site.html_run_enabled);
    body["comments_site_enabled"] = json!(comments.unwrap_or(false));
    // 沒有文字的 PDF（掃描檔）搜尋不到內容。
    let is_blank: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM documents_document d JOIN documents_version v ON v.id = d.current_version_id
         WHERE d.id = $1 AND d.format = 'pdf' AND v.search_text = '')",
    )
    .bind(id)
    .fetch_one(&app.pool)
    .await?;
    body["has_text"] = json!(!is_blank);
    body["clipped"] = json!(clipper::source_of(&mut *app.pool.acquire().await?, id).await?);
    web::ok(body)
}

pub async fn show(State(app): State<App>, visit: Visit, Id(id): Id) -> Answer {
    require(&app.pool, visible_to(&app.pool, &*visit.member()?).await?, id).await?;
    detail(&app, &visit, id, true).await
}

pub async fn update(State(app): State<App>, visit: Visit, Id(id): Id, request: Request) -> Answer {
    let user = visit.member()?;
    require_editor(&user)?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let changes = Changes::read(&app.pool, &mut fields, false).await?;
    fields.done()?;
    let (visible, site) = (visible_to(&app.pool, &user).await?, Site::current(&app.pool).await?);
    let mut db = app.pool.begin().await?;
    let stale = change(&mut db, &app, &site, user.id, visible, id, changes).await?;
    db.commit().await?;
    files::remove(stale);
    detail(&app, &visit, id, false).await
}

pub async fn delete(State(app): State<App>, visit: Visit, Id(id): Id) -> Answer {
    let user = visit.member()?;
    require_editor(&user)?;
    let visible = visible_to(&app.pool, &user).await?;
    let mut db = app.pool.begin().await?;
    move_to_trash(&mut db, user.id, visible, id).await?;
    db.commit().await?;
    Ok(web::empty(StatusCode::NO_CONTENT))
}

/// 要改的設定；沒有提到的是 None。
#[derive(Default)]
pub struct Changes {
    pub title: Option<String>,
    pub category: Option<Option<Uuid>>,
    pub tags: Option<Vec<Uuid>>,
    pub presentation: Option<String>,
    pub gallery_layout: Option<String>,
    pub cover_image: Option<Option<Uuid>>,
    pub cover_crop: Option<Option<(i64, i64, i64)>>,
}

impl Changes {
    async fn read(pool: &PgPool, fields: &mut input::Fields<'_>, title_required: bool) -> sqlx::Result<Changes> {
        let title = fields.text("title", Text { most: 240, required: title_required, ..Text::required() });
        let category = fields.related(pool, "category", Table::Category, false).await?;
        let tags = fields.related_many(pool, "tags", Table::Tag).await?;
        let presentation = fields.choice("presentation", &["article", "gallery", "mistakes", "links"], false, false);
        let layouts = ["", "justified", "grid", "masonry", "vertical", "carousel"];
        let gallery_layout = fields.choice("gallery_layout", &layouts, false, true);
        let cover_image = fields.id_or_null("cover_image", false);
        let mut cover_crop = None;
        if let Some(given) = fields.inner("cover_crop") {
            cover_crop = Some(None);
            if let Some(part) = given {
                let mut inner = input::Fields::of(&part);
                let mut number = |name: &str, least| inner.number(name, Some((least, i64::MAX)), false);
                match (number("x", 0), number("y", 0), number("width", 1)) {
                    (Some(x), Some(y), Some(width)) => cover_crop = Some(Some((x, y, width))),
                    _ => drop(fields.errors.insert("cover_crop".into(), Value::Object(inner.errors))),
                }
            }
        }
        Ok(Changes { title, category, tags, presentation, gallery_layout, cover_image, cover_crop })
    }
}

pub async fn set_tags(db: &mut PgConnection, document: Uuid, tags: &[Uuid]) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM documents_document_tags WHERE document_id = $1 AND tag_id <> ALL($2)")
        .bind(document)
        .bind(tags)
        .execute(&mut *db)
        .await?;
    sqlx::query("INSERT INTO documents_document_tags (document_id, tag_id) SELECT $1, unnest($2::uuid[]) ON CONFLICT DO NOTHING")
        .bind(document)
        .bind(tags)
        .execute(db)
        .await?;
    Ok(())
}

/// 改一份文件的設定並記錄動態。回傳交易成功後可以刪掉的舊封面檔。
pub async fn change(
    db: &mut PgConnection,
    app: &App,
    site: &Site,
    actor: Uuid,
    visible: &str,
    id: Uuid,
    changes: Changes,
) -> Result<Vec<std::path::PathBuf>, Error> {
    let refuse = |name: &str, problem: &str| Err(Error::Invalid(json!({ name: problem })));
    lock(db, visible, id).await?;
    let before = Snapshot::take(db, id).await?;
    let presentation = changes.presentation.as_ref().unwrap_or(&before.presentation);
    if *presentation != before.presentation {
        let either = |kind: &str| presentation == kind || before.presentation == kind;
        if before.format != "md" {
            return refuse("presentation", "只有 Markdown 文件可以使用相簿模式。");
        }
        if either("mistakes") {
            return refuse("presentation", "錯題本和其他文件不能互相轉換。");
        }
        if either("links") {
            return refuse("presentation", "連結本和其他文件不能互相轉換。");
        }
    }
    let (mut cover, mut crop) = (before.cover_image_id, before.crop().cloned());
    if let Some(wanted) = changes.cover_image {
        if let Some(image) = wanted {
            let own: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM documents_documentimage WHERE id = $1 AND document_id = $2)")
                .bind(image)
                .bind(id)
                .fetch_one(&mut *db)
                .await?;
            if !own {
                return refuse("cover_image", "封面只能使用這份文件的圖片。");
            }
        }
        if wanted != cover {
            crop = None;
        }
        cover = wanted;
    }
    if let Some(wanted) = changes.cover_crop {
        crop = None;
        if let Some((x, y, width)) = wanted {
            let image: Option<(i32, i32)> = sqlx::query_as("SELECT width, height FROM documents_documentimage WHERE id = $1")
                .bind(cover)
                .fetch_optional(&mut *db)
                .await?;
            let Some((across, down)) = image else { return refuse("cover_crop", "請先設定封面。") };
            let (across, down) = (i64::from(across), i64::from(down));
            if width < covers::largest_width((across, down), &site.cover_ratio).min(320) {
                return refuse("cover_crop", "選取的範圍太小。");
            }
            let fits = |start: i64, size: i64, most: i64| start.checked_add(size).is_some_and(|end| end <= most);
            if !fits(x, width, across) || !fits(y, covers::crop_height(width, &site.cover_ratio), down) {
                return refuse("cover_crop", "選取的範圍超出圖片。");
            }
            crop = Some(json!({ "cx": x + width / 2, "cy": y + covers::crop_height(width, &site.cover_ratio) / 2, "width": width }));
        }
    }
    let mut stale = Vec::new();
    if let Some(old) = before.cover_image_id
        && before.crop().is_some()
        && (cover != before.cover_image_id || crop.as_ref() != before.crop())
    {
        let folder = app.config.documents.join(format!("images/{id}/thumbs"));
        let is_old = |name: &str| name.starts_with(&format!("{old}.cover-")) && name.ends_with(".webp");
        if let Ok(entries) = std::fs::read_dir(folder) {
            stale.extend(entries.flatten().filter(|entry| entry.file_name().to_str().is_some_and(is_old)).map(|entry| entry.path()));
        }
    }
    if let Some(tags) = &changes.tags {
        set_tags(db, id, tags).await?;
    }
    sqlx::query(
        "UPDATE documents_document SET title = $2, category_id = $3, presentation = $4, gallery_layout = $5, cover_image_id = $6,
            cover_crop = $7, updated_at = clock_timestamp() WHERE id = $1",
    )
    .bind(id)
    .bind(changes.title.as_ref().unwrap_or(&before.title))
    .bind(changes.category.unwrap_or(before.category_id))
    .bind(presentation)
    .bind(changes.gallery_layout.as_ref().unwrap_or(&before.gallery_layout))
    .bind(cover)
    .bind(crop)
    .execute(&mut *db)
    .await?;
    before.record_changes(db, id, actor).await?;
    Ok(stale)
}

async fn move_to_trash(db: &mut PgConnection, actor: Uuid, visible: &str, id: Uuid) -> Result<(), Error> {
    lock(db, visible, id).await?;
    publishing::withdraw(db, id, actor).await?;
    sqlx::query(
        "UPDATE documents_document SET is_trashed = true, trashed_at = clock_timestamp(), updated_at = clock_timestamp() WHERE id = $1",
    )
    .bind(id)
    .execute(&mut *db)
    .await?;
    crate::trash::audit(db, id, actor, "trashed").await?;
    activity::record(db, id, actor, "trashed", None, Value::Null).await?;
    Ok(())
}

/// 一次改很多份；全部成功或全部不改。
pub async fn bulk(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    let (pool, user) = (&app.pool, visit.member()?);
    require_editor(&user)?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let ids = fields.ids("ids", Some("Ensure this field has at least 1 elements."), BULK_LIMIT);
    let action = fields.choice("action", &["move", "add_tags", "remove_tags", "trash", "organize", "withdraw"], true, false);
    let category = fields.related(pool, "category", Table::Category, false).await?;
    let tags = fields.related_many(pool, "tags", Table::Tag).await?;
    fields.done()?;
    let (mut ids, action, tags) = (ids.unwrap_or_default(), action.unwrap_or_default(), tags.unwrap_or_default());
    let refuse = |name: &str, problem: &str| Err(Error::Invalid(json!({ name: [problem] })));
    match action.as_str() {
        "move" if category.is_none() => return refuse("category", "請選擇要移動到的集合。"),
        "add_tags" | "remove_tags" if tags.is_empty() => return refuse("tags", "請選擇標籤。"),
        "organize" if category.is_none() && tags.is_empty() => return refuse("detail", "請選擇集合或標籤。"),
        "withdraw" if user.role != Role::Admin => return Err(Error::Denied("只有 Admin 可以下架文章。".into())),
        "withdraw" if user.must_set_up_mfa(pool).await? => return Err(Error::MfaRequired),
        _ => {}
    }
    let mut seen = std::collections::HashSet::new();
    ids.retain(|id| seen.insert(*id));

    let (visible, site) = (visible_to(pool, &user).await?, Site::current(pool).await?);
    let mut db = pool.begin().await?;
    // 固定的順序鎖住，同時有兩個批次時才不會互相等待。
    let sql =
        format!("SELECT d.id FROM documents_document d WHERE d.id = ANY($1) AND NOT d.is_trashed AND {visible} ORDER BY d.id FOR UPDATE");
    let found: Vec<Uuid> = sqlx::query_scalar(AssertSqlSafe(sql)).bind(&ids).fetch_all(&mut *db).await?;
    let missing: Vec<Uuid> = ids.iter().filter(|id| !found.contains(id)).copied().collect();
    if !missing.is_empty() {
        let problem = "部分文件已不存在或已移入回收桶，請重新整理後再試。";
        return Err(Error::Invalid(json!({ "ids": problem, "missing": missing })));
    }
    let (mut count, mut stale) = (ids.len(), Vec::new());
    if action == "withdraw" {
        count = 0;
    }
    for id in ids {
        let mut changes = Changes::default();
        match action.as_str() {
            "withdraw" => {
                count += usize::from(publishing::withdraw(&mut db, id, user.id).await?);
                continue;
            }
            "trash" => {
                move_to_trash(&mut db, user.id, visible, id).await?;
                continue;
            }
            "move" => changes.category = category,
            _ => {
                let now = Snapshot::take(&mut db, id).await?;
                let current: Vec<Uuid> = now.tags.iter().map(|(id, _)| *id).collect();
                let mut wanted: Vec<Uuid> = current.clone();
                if action == "remove_tags" {
                    wanted.retain(|id| !tags.contains(id));
                } else {
                    wanted.extend(tags.iter().filter(|id| !current.contains(id)));
                }
                if wanted.len() != current.len() {
                    changes.tags = Some(wanted);
                }
                if action == "organize" {
                    changes.category = category.filter(|category| *category != now.category_id);
                }
                if changes.tags.is_none() && changes.category.is_none() {
                    continue;
                }
            }
        }
        stale.extend(change(&mut db, &app, &site, user.id, visible, id, changes).await?);
    }
    db.commit().await?;
    files::remove(stale);
    web::ok(json!({ "count": count }))
}

/// 管理員選擇 HTML 文件要看靜態版還是可以執行。
pub async fn html_mode(State(app): State<App>, visit: Visit, Id(id): Id, request: Request) -> Answer {
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let mode = fields.choice("html_mode", &["static", "interactive"], true, false);
    fields.done()?;
    let mut db = app.pool.begin().await?;
    lock(&mut db, VISIBLE, id).await?;
    let (format, before): (String, String) =
        sqlx::query_as("SELECT format, html_mode FROM documents_document WHERE id = $1").bind(id).fetch_one(&mut *db).await?;
    if format != "html" {
        return Err(Error::Invalid(json!({ "html_mode": "只有 HTML 文件可以選擇顯示方式。" })));
    }
    let mode = mode.unwrap_or_default();
    if before != mode {
        let detail = json!({ "html_mode": { "from": before, "to": mode } });
        activity::record(&mut db, id, user.id, "metadata", None, detail).await?;
        sqlx::query("UPDATE documents_document SET html_mode = $2, updated_at = clock_timestamp() WHERE id = $1")
            .bind(id)
            .bind(&mode)
            .execute(&mut *db)
            .await?;
    }
    db.commit().await?;
    web::ok(json!({ "html_mode": mode, "html_run_site_enabled": Site::current(&app.pool).await?.html_run_enabled }))
}

// ---- 個人的收藏與最近看過 ------------------------------------------------------------------

pub async fn favorite(State(app): State<App>, visit: Visit, Id(id): Id) -> Answer {
    let user = visit.member()?;
    require(&app.pool, visible_to(&app.pool, &user).await?, id).await?;
    let sql = if visit.method == axum::http::Method::PUT {
        "INSERT INTO documents_favorite (user_id, document_id, created_at) VALUES ($1, $2, now()) ON CONFLICT DO NOTHING"
    } else {
        "DELETE FROM documents_favorite WHERE user_id = $1 AND document_id = $2"
    };
    sqlx::query(sql).bind(user.id).bind(id).execute(&app.pool).await?;
    Ok(web::empty(StatusCode::NO_CONTENT))
}

/// 記下剛才看過，只留最近 50 份。
pub async fn record_view(State(app): State<App>, visit: Visit, Id(id): Id) -> Answer {
    let user = visit.member()?;
    require(&app.pool, visible_to(&app.pool, &user).await?, id).await?;
    let mut db = app.pool.begin().await?;
    sqlx::query(
        "INSERT INTO documents_documentview (user_id, document_id, viewed_at) VALUES ($1, $2, clock_timestamp())
         ON CONFLICT (user_id, document_id) DO UPDATE SET viewed_at = excluded.viewed_at",
    )
    .bind(user.id)
    .bind(id)
    .execute(&mut *db)
    .await?;
    sqlx::query(
        "DELETE FROM documents_documentview WHERE id IN
            (SELECT id FROM documents_documentview WHERE user_id = $1 ORDER BY viewed_at DESC OFFSET $2)",
    )
    .bind(user.id)
    .bind(RECENT_LIMIT)
    .execute(&mut *db)
    .await?;
    db.commit().await?;
    Ok(web::empty(StatusCode::NO_CONTENT))
}

pub async fn recent(State(app): State<App>, visit: Visit) -> Answer {
    let (user, query) = (visit.member()?, visit.query());
    let limit = input::alone(query.get("limit").unwrap_or("10"), |f, name| f.number(name, Some((1, RECENT_LIMIT)), false))?;
    let visible = visible_to(&app.pool, &user).await?;
    let views: Vec<(Uuid, DateTime<Utc>)> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT d.id, w.viewed_at FROM documents_documentview w JOIN documents_document d ON d.id = w.document_id
         WHERE w.user_id = $1 AND NOT d.is_trashed AND {visible} ORDER BY w.viewed_at DESC LIMIT $2"
    )))
    .bind(user.id)
    .bind(limit)
    .fetch_all(&app.pool)
    .await?;
    let site = Site::current(&app.pool).await?;
    let ids: Vec<Uuid> = views.iter().map(|(id, _)| *id).collect();
    let results = rows(&app.pool, user.id, &ids).await?;
    let results = results.iter().filter_map(|row| {
        let mut body = row.list_payload(&app, &site);
        body["viewed_at"] = json!(web::time(views.iter().find(|(id, _)| *id == row.id)?.1));
        Some(body)
    });
    web::ok(json!({ "results": results.collect::<Vec<_>>() }))
}

// ---- 動態 ----------------------------------------------------------------------------------

#[derive(FromRow)]
struct Entry {
    id: i64,
    action: String,
    actor: Option<String>,
    version_number: Option<i32>,
    detail: Json<Value>,
    created_at: DateTime<Utc>,
    document_id: Uuid,
    title: String,
    format: String,
}

async fn activities(app: &App, visit: &Visit, only: &str, bind: Option<Uuid>) -> Answer {
    const SIZE: i64 = 20;
    let user = visit.member()?;
    let page = input::page(&visit.query(), 10_000)?;
    let visible = visible_to(&app.pool, &user).await?;
    let mut found: Vec<Entry> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT a.id, a.action, coalesce(nullif(u.display_name, ''), u.username) AS actor, a.version_number, a.detail, a.created_at,
            a.document_id, d.title, d.format
         FROM documents_documentactivity a JOIN documents_document d ON d.id = a.document_id LEFT JOIN users_user u ON u.id = a.actor_id
         WHERE NOT d.is_trashed AND {visible} AND {only} ORDER BY a.created_at DESC, a.id DESC LIMIT $2 OFFSET $3"
    )))
    .bind(bind)
    .bind(SIZE + 1)
    .bind((page - 1) * SIZE)
    .fetch_all(&app.pool)
    .await?;
    let has_more = found.len() as i64 > SIZE;
    found.truncate(SIZE as usize);
    let results = found.into_iter().map(|row| {
        json!({
            "id": row.id, "action": row.action, "actor": row.actor, "version_number": row.version_number, "detail": row.detail.0,
            "created_at": web::local_time(app, row.created_at),
            "document": { "id": row.document_id, "title": row.title, "format": row.format },
        })
    });
    web::ok(json!({ "page": page, "has_more": has_more, "results": results.collect::<Vec<_>>() }))
}

pub async fn document_activity(State(app): State<App>, visit: Visit, Id(id): Id) -> Answer {
    require(&app.pool, visible_to(&app.pool, &*visit.member()?).await?, id).await?;
    activities(&app, &visit, "a.document_id = $1", Some(id)).await
}

pub async fn activity_feed(State(app): State<App>, visit: Visit) -> Answer {
    let scope = visit.query().get("scope").unwrap_or("all").to_string();
    let scope = input::alone(&scope, |f, name| f.choice(name, &["all", "mine", "publish"], true, false))?;
    let only = match scope.as_str() {
        "mine" => "a.actor_id = $1",
        "publish" => "$1::uuid IS NULL AND a.action IN ('published', 'withdrawn')",
        _ => "$1::uuid IS NULL",
    };
    let mine = (scope == "mine").then_some(visit.member()?.id);
    activities(&app, &visit, only, mine).await
}
