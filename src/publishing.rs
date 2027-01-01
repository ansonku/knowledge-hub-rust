//! 發布與下架、首頁精選、公開站的統計（只限管理員）。

use std::collections::{HashMap, HashSet};

use axum::{
    extract::{Request, State},
    http::{Method, StatusCode},
};
use chrono::{DateTime, Days, NaiveDate, Utc};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, FromRow, PgConnection, types::Json};
use uuid::Uuid;

use crate::{
    App, activity, clipper,
    collections::Collections,
    documents,
    input::{Input, Text},
    notices,
    publication::{POPULAR_DAYS, featured_ids, today},
    site::Site,
    versions::{self, Stored},
    visit::Visit,
    web::{self, Answer, Error, Id},
};

const MAX_FEATURED: usize = 6;
const SPARK_DAYS: u64 = 15;

async fn record(db: &mut PgConnection, document: Uuid, actor: Uuid, action: &str) -> sqlx::Result<()> {
    let (number, title): (i32, String) = sqlx::query_as(
        "INSERT INTO documents_articlepublicationaudit (document_id, version_id, version_number, title, actor_id, action, created_at)
         SELECT p.document_id, p.version_id, v.number, p.title, $2, $3, clock_timestamp()
         FROM documents_articlepublication p JOIN documents_version v ON v.id = p.version_id WHERE p.document_id = $1
         RETURNING version_number, title",
    )
    .bind(document)
    .bind(actor)
    .bind(action)
    .fetch_one(&mut *db)
    .await?;
    if ["published", "withdrawn"].contains(&action) {
        notices::publication_changed(db, document, &title, actor, action == "published").await?;
    }
    let shown = if action == "withdrawn" { "withdrawn" } else { "published" };
    let detail = json!({ "republished": (action == "republished").then_some(true) });
    activity::record(db, document, actor, shown, Some(number), detail).await
}

/// 從公開站移除；本來就沒有公開時回傳 false。
pub async fn withdraw(db: &mut PgConnection, document: Uuid, actor: Uuid) -> sqlx::Result<bool> {
    let is_public: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM documents_articlepublication WHERE document_id = $1)")
        .bind(document)
        .fetch_one(&mut *db)
        .await?;
    if !is_public {
        return Ok(false);
    }
    record(db, document, actor, "withdrawn").await?;
    sqlx::query("DELETE FROM documents_articlepublication WHERE document_id = $1").bind(document).execute(&mut *db).await?;
    // 下架後不再是首頁精選；重新公開也不會自動回來。
    let featured = sqlx::query("DELETE FROM documents_featuredarticle WHERE document_id = $1").bind(document).execute(&mut *db).await?;
    if featured.rows_affected() > 0 {
        activity::record(db, document, actor, "unfeatured", None, json!({ "automatic": true })).await?;
    }
    Ok(true)
}

pub async fn manage(State(app): State<App>, visit: Visit, Id(id): Id, request: Request) -> Answer {
    let user = visit.member()?;
    let visible = documents::visible_to(&app.pool, &user).await?;
    let method = visit.method.clone();
    if method == Method::GET {
        documents::require(&app.pool, visible, id).await?;
    } else {
        let mut db = app.pool.begin().await?;
        documents::lock(&mut db, visible, id).await?;
        if method == Method::DELETE {
            withdraw(&mut db, id, user.id).await?;
            db.commit().await?;
            return Ok(web::empty(StatusCode::NO_CONTENT));
        }
        publish(&app, &mut db, id, user.id, request).await?;
        db.commit().await?;
    }
    let title: String = sqlx::query_scalar("SELECT title FROM documents_document WHERE id = $1").bind(id).fetch_one(&app.pool).await?;
    let versions: Vec<(Uuid, i32)> = sqlx::query_as("SELECT id, number FROM documents_version WHERE document_id = $1 ORDER BY number DESC")
        .bind(id)
        .fetch_all(&app.pool)
        .await?;
    let publication: Option<(String, i32)> = sqlx::query_as(
        "SELECT p.title, v.number FROM documents_articlepublication p JOIN documents_version v ON v.id = p.version_id WHERE p.document_id = $1",
    )
    .bind(id)
    .fetch_optional(&app.pool)
    .await?;
    web::ok(json!({
        "title": title, "versions": versions.iter().map(|(id, number)| json!({ "id": id, "number": number })).collect::<Vec<_>>(),
        "publication": publication.map(|(title, number)| json!({ "title": title, "version__number": number })),
    }))
}

async fn publish(app: &App, db: &mut PgConnection, id: Uuid, actor: Uuid, request: Request) -> Result<(), Error> {
    let input = Input::read(app, request).await?;
    let mut fields = input.fields();
    let version = fields.id("version", true);
    let confirmed = fields.text("title", Text { most: 240, trim: false, ..Text::required() });
    fields.done()?;
    let (title, presentation, format): (String, String, String) =
        sqlx::query_as("SELECT title, presentation, format FROM documents_document WHERE id = $1").bind(id).fetch_one(&mut *db).await?;
    match presentation.as_str() {
        "mistakes" => return Err(Error::Invalid(json!({ "detail": "錯題本不能公開。" }))),
        "links" => return Err(Error::Invalid(json!({ "detail": "連結本不能公開。" }))),
        _ => {}
    }
    if clipper::source_of(db, id).await?.is_some() {
        return Err(Error::Invalid(json!({ "detail": "收藏的文章不能公開。要分享給別人，請傳原文網址。" })));
    }
    if format == "pdf" {
        return Err(Error::Invalid(json!({ "detail": "PDF 文件不能公開，只有登入的成員看得到。" })));
    }
    if confirmed.as_ref() != Some(&title) {
        return Err(Error::Invalid(json!(["文件標題已變更，請重新開啟發布設定後確認。"])));
    }
    let version: Option<Stored> = sqlx::query_as(
        "SELECT v.id, v.number, v.path, v.filename, v.sha256, v.size, d.format FROM documents_version v
         JOIN documents_document d ON d.id = v.document_id WHERE v.id = $1 AND d.id = $2",
    )
    .bind(version)
    .bind(id)
    .fetch_optional(&mut *db)
    .await?;
    let version = version.ok_or(Error::Missing("Version"))?;
    let version_id = version.id;
    let (body, search_text) = versions::body(app, id, version).await?;
    // xmax 是 0 代表新增，不是更新。
    let created: bool = sqlx::query_scalar(
        "INSERT INTO documents_articlepublication (document_id, version_id, title, format, body, search_text, published_at)
         VALUES ($1, $2, $3, $4, $5, $6, clock_timestamp())
         ON CONFLICT (document_id) DO UPDATE SET version_id = excluded.version_id, title = excluded.title, format = excluded.format,
            body = excluded.body, search_text = excluded.search_text, published_at = excluded.published_at
         RETURNING xmax = 0",
    )
    .bind(id)
    .bind(version_id)
    .bind(title)
    .bind(format)
    .bind(body)
    .bind(search_text)
    .fetch_one(&mut *db)
    .await?;
    record(db, id, actor, if created { "published" } else { "republished" }).await?;
    Ok(())
}

// ---- 首頁精選 ------------------------------------------------------------------------------

pub async fn featured(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    if visit.method == Method::PUT {
        set_featured(&app, visit.member()?.id, request).await?;
    }
    let ids = featured_ids(&app.pool).await?;
    let rows: Vec<(Uuid, String, Option<Uuid>)> = sqlx::query_as(
        "SELECT p.document_id, p.title, d.category_id FROM documents_articlepublication p JOIN documents_document d ON d.id = p.document_id
         WHERE p.document_id = ANY($1) ORDER BY array_position($1, p.document_id)",
    )
    .bind(&ids)
    .fetch_all(&app.pool)
    .await?;
    let collections = Collections::load(&app.pool).await?;
    let results =
        rows.iter().map(|(id, title, category)| json!({ "document_id": id, "title": title, "path": collections.path(*category) }));
    web::ok(json!({ "max": MAX_FEATURED, "results": results.collect::<Vec<_>>() }))
}

async fn set_featured(app: &App, actor: Uuid, request: Request) -> Result<(), Error> {
    let input = Input::read(app, request).await?;
    let mut fields = input.fields();
    let wanted = fields.ids("documents", None, MAX_FEATURED);
    fields.done()?;
    let wanted = wanted.unwrap_or_default();
    let refuse = |problem: String| Err(Error::Invalid(json!({ "documents": problem })));
    if wanted.iter().collect::<HashSet<_>>().len() != wanted.len() {
        return refuse("同一篇文章只能精選一次。".into());
    }
    let mut db = app.pool.begin().await?;
    // 鎖住網站設定那一筆，兩個人同時改時才會一個接一個。
    Site::lock(&mut db).await?;
    let public: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM documents_articlepublication p JOIN documents_document d ON d.id = p.document_id
         WHERE NOT d.is_trashed AND p.document_id = ANY($1)",
    )
    .bind(&wanted)
    .fetch_one(&mut *db)
    .await?;
    if public as usize != wanted.len() {
        return refuse(format!("只能精選公開中的文章（{} 篇不符合）。", wanted.len() - public as usize));
    }
    let before: Vec<Uuid> = sqlx::query_scalar("DELETE FROM documents_featuredarticle RETURNING document_id").fetch_all(&mut *db).await?;
    sqlx::query(
        "INSERT INTO documents_featuredarticle (document_id, position, created_at)
         SELECT id, at - 1, clock_timestamp() FROM unnest($1::uuid[]) WITH ORDINALITY AS t(id, at)",
    )
    .bind(&wanted)
    .execute(&mut *db)
    .await?;
    for id in wanted.iter().filter(|id| !before.contains(id)) {
        activity::record(&mut db, *id, actor, "featured", None, Value::Null).await?;
    }
    for id in before.iter().filter(|id| !wanted.contains(id)) {
        activity::record(&mut db, *id, actor, "unfeatured", None, Value::Null).await?;
    }
    db.commit().await?;
    Ok(())
}

// ---- 瀏覽統計 ------------------------------------------------------------------------------

/// 從 `days` 天前到今天的每一天。
fn days_until(today: NaiveDate, days: u64) -> Vec<NaiveDate> {
    (0..days).rev().map(|ago| today - Days::new(ago)).collect()
}

pub async fn document_views(State(app): State<App>, Id(id): Id) -> Answer {
    documents::require(&app.pool, "true", id).await?;
    let days = days_until(today(&app), POPULAR_DAYS);
    let counts: Vec<(NaiveDate, i32)> =
        sqlx::query_as("SELECT day, count FROM documents_articleviewdaily WHERE document_id = $1 AND day >= $2")
            .bind(id)
            .bind(days[0])
            .fetch_all(&app.pool)
            .await?;
    let total: i64 = counts.iter().map(|(_, count)| i64::from(*count)).sum();
    let counts: HashMap<NaiveDate, i32> = counts.into_iter().collect();
    let daily: Vec<Value> = days.iter().map(|day| json!({ "day": day.to_string(), "count": counts.get(day).unwrap_or(&0) })).collect();
    web::ok(json!({ "days": POPULAR_DAYS, "total": total, "daily": daily }))
}

#[derive(FromRow)]
struct Published {
    document_id: Uuid,
    title: String,
    published_at: DateTime<Utc>,
    version_id: Uuid,
    number: i32,
    current_version_id: Option<Uuid>,
    latest: Option<i32>,
    category_id: Option<Uuid>,
    /// {日期: 次數}
    views: Json<HashMap<String, i64>>,
}

pub async fn overview(State(app): State<App>, visit: Visit) -> Answer {
    let query = visit.query();
    let days = match query.get("days") {
        Some("7") => 7,
        _ => POPULAR_DAYS,
    };
    let today = today(&app);
    let (window, spark) = (days_until(today, days), days_until(today, SPARK_DAYS));
    let rows: Vec<Published> = sqlx::query_as(AssertSqlSafe(
        "SELECT p.document_id, p.title, p.published_at, p.version_id, v.number, d.current_version_id, cv.number AS latest, d.category_id,
            (SELECT coalesce(json_object_agg(w.day, w.count), '{}') FROM documents_articleviewdaily w
             WHERE w.document_id = p.document_id AND w.day >= $1) AS views
         FROM documents_articlepublication p JOIN documents_document d ON d.id = p.document_id JOIN documents_version v ON v.id = p.version_id
         LEFT JOIN documents_version cv ON cv.id = d.current_version_id WHERE NOT d.is_trashed",
    ))
    .bind(window[0].min(spark[0]))
    .fetch_all(&app.pool)
    .await?;
    let collections = Collections::load(&app.pool).await?;
    let featured = featured_ids(&app.pool).await?;
    let on = |row: &Published, day: &NaiveDate| row.views.0.get(&day.to_string()).copied().unwrap_or(0);
    let mut articles: Vec<(i64, &Published, Value)> = rows
        .iter()
        .map(|row| {
            let latest = row.latest.unwrap_or(row.number);
            let total: i64 = window.iter().map(|day| on(row, day)).sum();
            let body = json!({
                "document_id": row.document_id, "title": row.title, "published_at": web::time(row.published_at),
                "path": collections.path(row.category_id), "published_version": row.number, "latest_version": latest,
                "behind": (latest - row.number).max(0), "published_version_id": row.version_id,
                "latest_version_id": row.current_version_id.unwrap_or(row.version_id), "total": total,
                "spark": spark.iter().map(|day| on(row, day)).collect::<Vec<_>>(), "featured": featured.contains(&row.document_id),
            });
            (total, row, body)
        })
        .collect();
    articles.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.title.cmp(&b.1.title)));
    let daily: Vec<(NaiveDate, i64)> = window.iter().map(|day| (*day, rows.iter().map(|row| on(row, day)).sum())).collect();
    web::ok(json!({
        "days": days, "total": daily.iter().map(|(_, count)| count).sum::<i64>(),
        "daily": daily.iter().map(|(day, count)| json!({ "day": day.to_string(), "count": count })).collect::<Vec<_>>(),
        "articles": articles.iter().map(|(.., body)| body).collect::<Vec<_>>(),
        "lagging": articles.iter().filter(|(.., body)| body["behind"] != 0).count(),
        "idle": articles.iter().filter(|(total, ..)| *total == 0).count(),
        "featured": featured, "featured_max": MAX_FEATURED,
    }))
}
