//! 會員閱讀（/read/）：和公開站相同的版面，內容是成員看得到的所有文件。

use std::collections::HashMap;

use axum::extract::State;
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use sqlx::{AssertSqlSafe, FromRow, PgPool, Postgres, QueryBuilder};
use uuid::Uuid;

use crate::{
    App,
    collections::Collections,
    covers::add_covers,
    documents::{self, VISIBLE},
    input, links,
    publication::page_number,
    site::Site,
    text,
    versions::{self, Stored},
    visit::Visit,
    web::{self, Answer, Error, Id},
};

const PAGE_SIZE: i64 = 20;
const NAV_LIMIT: i64 = 2000;
const SAMPLE_LENGTH: usize = 2000;

/// 錯題本要標示有幾題；點開後會到工作區。
async fn mark_notebooks(pool: &PgPool, cards: &mut [Value], notebooks: &[Uuid]) -> sqlx::Result<()> {
    let counts = documents::question_counts(pool, notebooks).await?;
    for card in cards {
        let Some(id) = card["document_id"].as_str().and_then(|id| Uuid::parse_str(id).ok()).filter(|id| notebooks.contains(id)) else {
            continue;
        };
        let count = counts.get(&id).copied().unwrap_or(0);
        card["questions"] = json!(count);
        if card.get("excerpt").is_some() {
            card["excerpt"] = json!(format!("錯題本 · {count} 題"));
        }
    }
    Ok(())
}

/// id、標題、集合、更新時間、呈現方式。
type Listed = (Uuid, String, Option<Uuid>, DateTime<Utc>, String);

pub async fn nav(State(app): State<App>) -> Answer {
    let pool = &app.pool;
    let direct: Vec<(Uuid, i64)> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT d.category_id, count(*) FROM documents_document d
         WHERE NOT d.is_trashed AND {VISIBLE} AND d.category_id IS NOT NULL GROUP BY d.category_id"
    )))
    .fetch_all(pool)
    .await?;
    let rows: Vec<Listed> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT d.id, d.title, d.category_id, d.updated_at, d.presentation FROM documents_document d
         WHERE NOT d.is_trashed AND {VISIBLE} ORDER BY d.updated_at DESC, d.id LIMIT $1"
    )))
    .bind(NAV_LIMIT)
    .fetch_all(pool)
    .await?;
    let notebooks: Vec<Uuid> = rows.iter().filter(|row| row.4 == "mistakes").map(|row| row.0).collect();
    let mut articles: Vec<Value> = rows
        .into_iter()
        .map(|(id, title, collection, updated, _)| {
            json!({ "document_id": id, "title": title, "collection_id": collection, "updated_at": web::time(updated) })
        })
        .collect();
    add_covers(pool, &Site::current(pool).await?, false, &mut articles).await?;
    mark_notebooks(pool, &mut articles, &notebooks).await?;
    let collections = Collections::load(pool).await?;
    web::ok(json!({ "collections": collections.tree(&direct.into_iter().collect::<HashMap<_, _>>()), "articles": articles }))
}

#[derive(FromRow)]
struct Row {
    id: Uuid,
    title: String,
    format: String,
    updated_at: DateTime<Utc>,
    category_id: Option<Uuid>,
    public: bool,
    sample: Option<String>,
    text_length: Option<i64>,
    page_count: Option<i32>,
    presentation: String,
}

pub async fn articles(State(app): State<App>, visit: Visit) -> Answer {
    let (pool, query) = (&app.pool, visit.query());
    let collections = Collections::load(pool).await?;
    let keywords: String = query.text("q").chars().take(240).collect();
    let terms = text::terms_of(&keywords);
    let wanted = match query.get("collection").filter(|value| !value.is_empty()) {
        Some(value) => Some(collections.subtree(input::alone(value, |f, name| f.id(name, true))?)),
        None => None,
    };
    let filter = |sql: &mut QueryBuilder<Postgres>| {
        sql.push(
            " FROM documents_document d LEFT JOIN documents_category c ON c.id = d.category_id
             LEFT JOIN documents_version v ON v.id = d.current_version_id WHERE NOT d.is_trashed AND ",
        );
        sql.push(VISIBLE);
        documents::push_search(sql, &terms);
        match query.get("kind") {
            Some("album") => drop(sql.push(" AND d.presentation = 'gallery' AND d.format = 'md'")),
            Some("article") => drop(sql.push(" AND NOT (d.presentation = 'gallery' AND d.format = 'md') AND d.presentation <> 'mistakes'")),
            _ => {}
        }
        if let Some(ids) = &wanted {
            sql.push(" AND d.category_id = ANY(").push_bind(ids.clone()).push(")");
        }
    };
    let mut sql = QueryBuilder::new("SELECT count(*)");
    filter(&mut sql);
    let count: i64 = sql.build_query_scalar().fetch_one(pool).await?;
    let pages = ((count + PAGE_SIZE - 1) / PAGE_SIZE).max(1);
    let page = page_number(query.get("page"), pages);

    let mut sql = QueryBuilder::new(
        "SELECT d.id, d.title, d.format, d.updated_at, d.category_id, left(v.search_text, 2000) AS sample,
            length(v.search_text)::bigint AS text_length, v.page_count, d.presentation,
            EXISTS (SELECT 1 FROM documents_articlepublication p WHERE p.document_id = d.id) AS public",
    );
    filter(&mut sql);
    sql.push(" ORDER BY ");
    if !terms.is_empty() {
        documents::push_relevance(&mut sql, &terms);
        sql.push(" DESC, ");
    }
    sql.push("d.updated_at DESC, d.id LIMIT ").push_bind(PAGE_SIZE).push(" OFFSET ").push_bind((page - 1) * PAGE_SIZE);
    let rows: Vec<Row> = sql.build_query_as().fetch_all(pool).await?;

    let ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
    let mut matches = documents::matches(pool, &ids, &terms).await?;
    let mut cards: Vec<Value> = Vec::new();
    for row in &rows {
        let sample = row.sample.as_deref().unwrap_or("");
        // PDF 是用來查的，不是從頭讀完，頁數比閱讀時間有用。
        let minutes = (row.format != "pdf").then(|| text::reading_minutes(sample, row.text_length.unwrap_or(0)));
        let mut card = json!({
            "document_id": row.id, "title": row.title, "format": row.format, "updated_at": web::time(row.updated_at),
            "excerpt": text::summarise(sample, &row.title, &row.format),
            "reading_minutes": minutes, "page_count": row.page_count,
            "collection": collections.one(row.category_id), "path": collections.path(row.category_id), "public": row.public,
        });
        if !terms.is_empty() {
            card["matches"] = matches.remove(&row.id).unwrap_or_else(documents::no_match);
        }
        cards.push(card);
    }
    add_covers(pool, &Site::current(pool).await?, false, &mut cards).await?;
    let notebooks: Vec<Uuid> = rows.iter().filter(|row| row.presentation == "mistakes").map(|row| row.id).collect();
    mark_notebooks(pool, &mut cards, &notebooks).await?;
    web::ok(json!({ "results": cards, "page": page, "pages": pages, "count": count }))
}

#[derive(FromRow)]
struct Document {
    title: String,
    updated_at: DateTime<Utc>,
    category_id: Option<Uuid>,
    presentation: String,
    gallery_layout: String,
    html_mode: String,
    public: bool,
    page_count: Option<i32>,
    #[sqlx(flatten)]
    version: Stored,
}

pub async fn article(State(app): State<App>, visit: Visit, Id(id): Id) -> Answer {
    let pool = &app.pool;
    documents::require(pool, VISIBLE, id).await?;
    let found: Option<Document> = sqlx::query_as(
        "SELECT d.title, d.updated_at, d.category_id, d.presentation, d.gallery_layout, d.html_mode,
            EXISTS (SELECT 1 FROM documents_articlepublication p WHERE p.document_id = d.id) AS public,
            v.page_count, v.id, v.number, v.path, v.filename, v.sha256, v.size, d.format
         FROM documents_document d JOIN documents_version v ON v.id = d.current_version_id WHERE d.id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    let document = found.ok_or(Error::NoPage)?;
    let (version, number, format) = (document.version.id, document.version.number, document.version.format.clone());
    // PDF 沒有內文：畫面自己分段載入檔案。
    let is_pdf = format == "pdf";
    let (body, search_text) = if is_pdf { Default::default() } else { versions::body(&app, id, document.version).await? };
    let (mut sizes, mut linked) = (Map::new(), Vec::new());
    if format == "md" {
        let images: Vec<(Uuid, i32, i32)> = sqlx::query_as(
            "SELECT i.id, i.width, i.height FROM documents_documentimage i JOIN documents_versionimage v ON v.image_id = i.id
             WHERE v.version_id = $1 AND i.document_id = $2",
        )
        .bind(version)
        .bind(id)
        .fetch_all(pool)
        .await?;
        sizes.extend(images.into_iter().map(|(id, width, height)| (id.to_string(), json!([width, height]))));
        linked = links::readable_targets(pool, version).await?;
    }
    let site = Site::current(pool).await?;
    let collections = Collections::load(pool).await?;
    let sample: String = search_text.chars().take(SAMPLE_LENGTH).collect();
    web::ok(json!({
        "title": document.title, "format": format, "body": body, "updated_at": web::time(document.updated_at), "version_number": number,
        "reading_minutes": (!is_pdf).then(|| text::reading_minutes(&sample, search_text.chars().count() as i64)),
        "page_count": document.page_count, "version_id": version,
        "collection": collections.one(document.category_id), "path": collections.path(document.category_id), "public": document.public,
        "siblings": [], "image_sizes": sizes, "presentation": document.presentation, "gallery_layout": document.gallery_layout,
        "linked_documents": linked, "interactive": documents::can_run(&app, &visit.headers, &site, &format, &document.html_mode),
    }))
}
