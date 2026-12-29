//! 公開文章：列表、搜尋、內容、精選、熱門。訪客只看得到公開時的快照。

use std::collections::HashMap;

use axum::{
    extract::{ConnectInfo, RawQuery, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Days, NaiveDate, Utc};
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool, Postgres, QueryBuilder};
use uuid::Uuid;

use crate::{
    App,
    collections::Collections,
    covers::add_covers,
    site::Site,
    text,
    web::{self, Answer, Error, Id, Query},
};

const PAGE_SIZE: i64 = 20;
const NAV_LIMIT: i64 = 1000;
const SIBLING_LIMIT: i64 = 200;
const SNIPPET_SOURCE: i32 = 200_000;
pub const POPULAR_DAYS: u64 = 30;
const POPULAR_LIMIT: usize = 3;
const POPULAR_MINIMUM: usize = 3;

const FROM: &str = " FROM documents_articlepublication p JOIN documents_document d ON d.id = p.document_id WHERE NOT d.is_trashed";
const CARD: &str = "SELECT p.document_id, p.title, p.format, p.published_at, left(p.search_text, 2000) AS sample,
    length(p.search_text)::bigint AS text_length, d.category_id";

#[derive(FromRow)]
struct Article {
    document_id: Uuid,
    title: String,
    format: String,
    published_at: DateTime<Utc>,
    sample: String,
    text_length: i64,
    category_id: Option<Uuid>,
}

impl Article {
    fn card(&self, collections: &Collections) -> Value {
        json!({
            "path": collections.path(self.category_id), "document_id": self.document_id, "title": self.title, "format": self.format,
            "published_at": web::time(self.published_at), "excerpt": text::summarise(&self.sample, &self.title, &self.format),
            "reading_minutes": text::reading_minutes(&self.sample, self.text_length), "collection": collections.one(self.category_id),
        })
    }
}

/// Django 的 icontains：% _ \ 都當成一般文字。
pub fn like(term: &str) -> String {
    format!("%{}%", term.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"))
}

struct Filter {
    kind: Option<String>,
    terms: Vec<String>,
    collections: Option<Vec<Uuid>>,
}

impl Filter {
    fn apply(&self, sql: &mut QueryBuilder<Postgres>) {
        sql.push(FROM);
        match self.kind.as_deref() {
            Some("album") => sql.push(" AND d.presentation = 'gallery' AND d.format = 'md'"),
            Some("article") => sql.push(" AND NOT (d.presentation = 'gallery' AND d.format = 'md') AND d.presentation <> 'mistakes'"),
            _ => sql,
        };
        for term in &self.terms {
            sql.push(" AND (upper(p.title) LIKE upper(").push_bind(like(term));
            sql.push(") OR upper(p.search_text) LIKE upper(").push_bind(like(term)).push("))");
        }
        if let Some(ids) = &self.collections {
            sql.push(" AND d.category_id = ANY(").push_bind(ids.clone()).push(")");
        }
    }

    /// 搜尋時最相關的在前：標題 8 分、內文 1 分。
    fn order(&self, sql: &mut QueryBuilder<Postgres>) {
        sql.push(" ORDER BY ");
        if !self.terms.is_empty() {
            for (index, term) in self.terms.iter().enumerate() {
                sql.push(if index > 0 { " + " } else { "" });
                sql.push("CASE WHEN upper(p.title) LIKE upper(").push_bind(like(term)).push(") THEN 8 ELSE 0 END");
                sql.push(" + CASE WHEN upper(p.search_text) LIKE upper(").push_bind(like(term)).push(") THEN 1 ELSE 0 END");
            }
            sql.push(" DESC, ");
        }
        sql.push("p.published_at DESC, p.document_id");
    }
}

/// Django 的 Paginator.get_page：不是數字就給第一頁，超出範圍就給最後一頁。
pub fn page_number(asked: Option<&str>, pages: i64) -> i64 {
    let asked = asked.unwrap_or("").trim();
    let digits = asked.strip_prefix(['+', '-']).unwrap_or(asked);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return 1;
    }
    match asked.parse::<i64>() {
        Ok(number) if (1..=pages).contains(&number) => number,
        _ => pages,
    }
}

pub async fn articles(State(app): State<App>, RawQuery(raw): RawQuery) -> Answer {
    let query = Query::of(raw.as_deref());
    let collections = Collections::load(&app.pool).await?;
    let keywords: String = query.get("q").unwrap_or("").chars().take(240).collect();
    let wanted = match query.get("collection").filter(|value| !value.is_empty()) {
        Some(value) => {
            let id = Uuid::parse_str(value).map_err(|_| Error::Invalid(json!(["Must be a valid UUID."])))?;
            Some(collections.subtree(id))
        }
        None => None,
    };
    let filter = Filter { kind: query.get("kind").map(str::to_string), terms: text::terms_of(&keywords), collections: wanted };

    let mut sql = QueryBuilder::new("SELECT count(*)");
    filter.apply(&mut sql);
    let count: i64 = sql.build_query_scalar().fetch_one(&app.pool).await?;
    let pages = ((count + PAGE_SIZE - 1) / PAGE_SIZE).max(1);
    let page = page_number(query.get("page"), pages);

    let mut sql = QueryBuilder::new(CARD);
    filter.apply(&mut sql);
    filter.order(&mut sql);
    sql.push(" LIMIT ").push_bind(PAGE_SIZE).push(" OFFSET ").push_bind((page - 1) * PAGE_SIZE);
    let rows: Vec<Article> = sql.build_query_as().fetch_all(&app.pool).await?;

    let mut cards: Vec<Value> = rows.iter().map(|row| row.card(&collections)).collect();
    add_covers(&app.pool, &Site::current(&app.pool).await?, true, &mut cards).await?;
    if !filter.terms.is_empty() {
        let ids: Vec<Uuid> = rows.iter().map(|row| row.document_id).collect();
        let bodies: Vec<(Uuid, String)> =
            sqlx::query_as("SELECT document_id, left(search_text, $2) FROM documents_articlepublication WHERE document_id = ANY($1)")
                .bind(&ids)
                .bind(SNIPPET_SOURCE)
                .fetch_all(&app.pool)
                .await?;
        let bodies: HashMap<Uuid, String> = bodies.into_iter().collect();
        for (card, row) in cards.iter_mut().zip(&rows) {
            let body = bodies.get(&row.document_id).map_or("", String::as_str);
            card["matches"] = text::match_details(&filter.terms, &row.title, text::Labels::default(), body, &row.format);
        }
    }
    web::ok(json!({ "results": cards, "page": page, "pages": pages, "count": count }))
}

async fn public_tree(pool: &PgPool, collections: &Collections) -> sqlx::Result<Value> {
    let direct: Vec<(Uuid, i64)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT d.category_id, count(*){FROM} AND d.category_id IS NOT NULL GROUP BY d.category_id"
    )))
    .fetch_all(pool)
    .await?;
    Ok(collections.tree(&direct.into_iter().collect()))
}

pub async fn collections(State(app): State<App>) -> Answer {
    let collections = Collections::load(&app.pool).await?;
    web::ok(json!({ "results": public_tree(&app.pool, &collections).await? }))
}

pub async fn nav(State(app): State<App>) -> Answer {
    let collections = Collections::load(&app.pool).await?;
    let rows: Vec<(Uuid, String, Option<Uuid>, DateTime<Utc>)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT p.document_id, p.title, d.category_id, p.published_at{FROM} ORDER BY p.published_at DESC, p.document_id LIMIT $1"
    )))
    .bind(NAV_LIMIT)
    .fetch_all(&app.pool)
    .await?;
    let mut articles: Vec<Value> = rows
        .into_iter()
        .map(|(id, title, collection, at)| json!({ "document_id": id, "title": title, "collection_id": collection, "published_at": web::time(at) }))
        .collect();
    add_covers(&app.pool, &Site::current(&app.pool).await?, true, &mut articles).await?;
    web::ok(json!({ "collections": public_tree(&app.pool, &collections).await?, "articles": articles }))
}

async fn find(pool: &PgPool, id: Uuid) -> sqlx::Result<Option<Article>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!("{CARD}{FROM} AND p.document_id = $1"))).bind(id).fetch_optional(pool).await
}

#[derive(FromRow)]
struct Details {
    body: String,
    version_id: Uuid,
    presentation: String,
    gallery_layout: String,
    html_mode: String,
    document_format: String,
}

pub async fn article(State(app): State<App>, Id(id): Id) -> Answer {
    let pool = &app.pool;
    let row = find(pool, id).await?.ok_or(Error::Missing("ArticlePublication"))?;
    let details: Details = sqlx::query_as(
        "SELECT p.body, p.version_id, d.presentation, d.gallery_layout, d.html_mode, d.format AS document_format
         FROM documents_articlepublication p JOIN documents_document d ON d.id = p.document_id WHERE p.document_id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::Missing("ArticlePublication"))?;

    let mut siblings: Vec<Value> = Vec::new();
    if row.category_id.is_some() {
        let found: Vec<(Uuid, String)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT p.document_id, p.title{FROM} AND d.category_id = $1 ORDER BY p.published_at DESC, p.document_id LIMIT $2"
        )))
        .bind(row.category_id)
        .bind(SIBLING_LIMIT)
        .fetch_all(pool)
        .await?;
        siblings = found.into_iter().map(|(id, title)| json!({ "document_id": id, "title": title })).collect();
    }
    let (mut sizes, mut linked) = (serde_json::Map::new(), Vec::new());
    if row.format == "md" {
        let images: Vec<(Uuid, i32, i32)> = sqlx::query_as(
            "SELECT i.id, i.width, i.height FROM documents_documentimage i JOIN documents_versionimage v ON v.image_id = i.id
             WHERE v.version_id = $1 AND i.document_id = $2",
        )
        .bind(details.version_id)
        .bind(id)
        .fetch_all(pool)
        .await?;
        sizes.extend(images.into_iter().map(|(id, width, height)| (id.to_string(), json!([width, height]))));
        linked = sqlx::query_scalar::<_, Uuid>(sqlx::AssertSqlSafe(format!(
            "SELECT p.document_id{FROM} AND p.document_id IN (SELECT target_id FROM documents_versionlink WHERE version_id = $1)"
        )))
        .bind(details.version_id)
        .fetch_all(pool)
        .await?;
    }
    let runs = row.format == "html"
        && details.document_format == "html"
        && details.html_mode == "interactive"
        && Site::current(pool).await?.html_run_enabled;
    let collections = Collections::load(pool).await?;
    web::ok(json!({
        "title": row.title, "format": row.format, "body": details.body, "image_sizes": sizes,
        "presentation": details.presentation, "gallery_layout": details.gallery_layout, "linked_documents": linked,
        "published_at": web::time(row.published_at), "reading_minutes": text::reading_minutes(&row.sample, row.text_length),
        "collection": collections.one(row.category_id), "path": collections.path(row.category_id),
        "siblings": siblings, "interactive": runs,
    }))
}

/// 精選中而且仍然公開的文章，依順序。
pub async fn featured_ids(pool: &PgPool) -> sqlx::Result<Vec<Uuid>> {
    sqlx::query_scalar(
        "SELECT f.document_id FROM documents_featuredarticle f JOIN documents_articlepublication p ON p.document_id = f.document_id
         JOIN documents_document d ON d.id = f.document_id WHERE NOT d.is_trashed ORDER BY f.position",
    )
    .fetch_all(pool)
    .await
}

/// 依照 `ids` 的順序做成卡片。
async fn cards_for(pool: &PgPool, ids: &[Uuid]) -> sqlx::Result<Vec<Value>> {
    let rows: Vec<Article> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{CARD}{FROM} AND p.document_id = ANY($1)"))).bind(ids).fetch_all(pool).await?;
    let collections = Collections::load(pool).await?;
    let mut cards: Vec<Value> =
        ids.iter().filter_map(|id| rows.iter().find(|row| row.document_id == *id)).map(|row| row.card(&collections)).collect();
    add_covers(pool, &Site::current(pool).await?, true, &mut cards).await?;
    Ok(cards)
}

pub async fn featured(State(app): State<App>) -> Answer {
    let ids = featured_ids(&app.pool).await?;
    web::ok(json!({ "results": cards_for(&app.pool, &ids).await? }))
}

pub fn today(app: &App) -> NaiveDate {
    Utc::now().with_timezone(&app.config.time_zone).date_naive()
}

/// 近 30 天最多人看的三篇。瀏覽數不公開，只看得出排名。
pub async fn popular(State(app): State<App>) -> Answer {
    let skipped = featured_ids(&app.pool).await?;
    let ranked: Vec<Uuid> = sqlx::query_scalar(
        "SELECT v.document_id FROM documents_articleviewdaily v JOIN documents_articlepublication p ON p.document_id = v.document_id
         JOIN documents_document d ON d.id = v.document_id
         WHERE v.day >= $1 AND NOT d.is_trashed AND v.document_id <> ALL($2)
         GROUP BY v.document_id ORDER BY sum(v.count) DESC, v.document_id",
    )
    .bind(today(&app) - Days::new(POPULAR_DAYS - 1))
    .bind(&skipped)
    .fetch_all(&app.pool)
    .await?;
    if ranked.len() < POPULAR_MINIMUM {
        return web::ok(json!({ "results": [] }));
    }
    web::ok(json!({ "results": cards_for(&app.pool, &ranked[..POPULAR_LIMIT]).await? }))
}

/// 瀏覽一次。只記每篇每天的次數，不記是誰。
pub async fn record_view(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Id(id): Id,
) -> Answer {
    app.views.check(&web::client_address(&headers, peer)).map_err(Error::Throttled)?;
    let found = find(&app.pool, id).await?;
    if found.is_none() {
        return Err(Error::Missing("ArticlePublication"));
    }
    sqlx::query(
        "INSERT INTO documents_articleviewdaily (document_id, day, count) VALUES ($1, $2, 1)
         ON CONFLICT (document_id, day) DO UPDATE SET count = documents_articleviewdaily.count + 1",
    )
    .bind(id)
    .bind(today(&app))
    .execute(&app.pool)
    .await?;
    Ok(web::empty(StatusCode::NO_CONTENT))
}

// ---- /articles/ 的入口頁 -------------------------------------------------------------------
// Nginx 收到 X-Accel-Redirect 後送出 Vue 的 index.html，並把 <title> 換成 X-Hub-Head。
// 標頭只能是 ASCII，所以先做 HTML 跳脫，其他文字寫成數字代碼。

fn head_value(value: &str) -> String {
    let mut out = String::new();
    for c in text::shorten(&text::normalize(value), 120).chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            c if c.is_ascii() => out.push(c),
            c => out.push_str(&format!("&#{};", c as u32)),
        }
    }
    out
}

struct Head<'a> {
    title: &'a str,
    description: &'a str,
    path: &'a str,
    kind: &'a str,
    image: Option<Uuid>,
}

fn entry_page(app: &App, site: &Site, head: Head) -> Response {
    let (title, description) = (head_value(head.title), head_value(head.description));
    let origin = &app.config.public_origin;
    let mut markup = format!(
        "<title>{title}</title><meta name=\"description\" content=\"{description}\"><meta property=\"og:site_name\" content=\"{}\">\
         <meta property=\"og:type\" content=\"{}\"><meta property=\"og:title\" content=\"{title}\">\
         <meta property=\"og:description\" content=\"{description}\"><meta property=\"og:url\" content=\"{}\">",
        head_value(&site.name),
        head.kind,
        head_value(&format!("{origin}{}", head.path)),
    );
    if let Some(image) = head.image {
        markup.push_str(&format!(
            "<meta property=\"og:image\" content=\"{}\"><meta name=\"twitter:card\" content=\"summary_large_image\">",
            head_value(&format!("{origin}/api/images/{image}/"))
        ));
    }
    let Ok(markup) = HeaderValue::from_str(&markup) else { return web::empty(StatusCode::INTERNAL_SERVER_ERROR) };
    let mut response = web::empty(StatusCode::OK);
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    headers.insert("x-accel-redirect", HeaderValue::from_static("/index.html"));
    headers.insert("x-hub-head", markup);
    response
}

pub async fn site_page(State(app): State<App>) -> Answer {
    let site = Site::current(&app.pool).await?;
    let description = if site.tagline.is_empty() { &site.name } else { &site.tagline };
    Ok(entry_page(&app, &site, Head { title: &site.name, description, path: "/articles/", kind: "website", image: None }))
}

pub async fn article_page(State(app): State<App>, Id(id): Id) -> Answer {
    let Some(row) = find(&app.pool, id).await? else { return Ok(web::empty(StatusCode::NOT_FOUND).into_response()) };
    let site = Site::current(&app.pool).await?;
    let image: Option<Uuid> =
        sqlx::query_scalar("SELECT cover_image_id FROM documents_document WHERE id = $1").bind(id).fetch_one(&app.pool).await?;
    let summary = text::summarise(&row.sample, &row.title, &row.format);
    let description = [&summary, &site.tagline, &site.name].into_iter().find(|value| !value.is_empty()).map_or("", String::as_str);
    let title = format!("{} · {}", row.title, site.name);
    Ok(entry_page(&app, &site, Head { title: &title, description, path: &format!("/articles/{id}/"), kind: "article", image }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_numbers_follow_django() {
        for (asked, expected) in
            [(None, 1), (Some("abc"), 1), (Some(" 2 "), 2), (Some("0"), 3), (Some("-1"), 3), (Some("99999999999999999999"), 3)]
        {
            assert_eq!(page_number(asked, 3), expected, "{asked:?}");
        }
    }

    #[test]
    fn head_text_cannot_leave_its_attribute() {
        assert_eq!(head_value("\"><script>\r\n文"), "&quot;&gt;&lt;script&gt; &#25991;");
    }

    #[test]
    fn wildcards_are_plain_text() {
        assert_eq!(like(r"50%_\"), r"%50\%\_\\%");
    }
}
