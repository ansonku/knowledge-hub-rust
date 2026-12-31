//! 回收桶：列表、還原、永久刪除。

use axum::{
    Json,
    extract::{Request, State},
    http::StatusCode,
    response::IntoResponse,
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, FromRow, PgConnection};
use uuid::Uuid;

use crate::{
    App, activity,
    documents::{self, PAGE_SIZE},
    files,
    input::{self, Input, Text},
    versions,
    visit::Visit,
    web::{self, Answer, Error, Id},
};

pub async fn audit(db: &mut PgConnection, document: Uuid, actor: Uuid, action: &str) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO documents_documenttrashaudit (document_id, title, actor_id, action, version_count, created_at)
         SELECT id, title, $2, $3, (SELECT count(*) FROM documents_version WHERE document_id = $1), clock_timestamp()
         FROM documents_document WHERE id = $1",
    )
    .bind(document)
    .bind(actor)
    .bind(action)
    .execute(db)
    .await
    .map(drop)
}

#[derive(FromRow)]
struct Row {
    id: Uuid,
    title: String,
    format: String,
    presentation: String,
    category: Option<String>,
    category_id: Option<Uuid>,
    at: DateTime<Utc>,
    version_count: i64,
    trashed_by: Option<String>,
}

pub async fn list(State(app): State<App>, visit: Visit) -> Answer {
    let user = visit.member()?;
    documents::require_editor(&user)?;
    let page = input::page(&visit.query(), 1_000_000)?;
    let allowed = documents::allowed_to(&app.pool, &user).await?;
    let count: i64 =
        sqlx::query_scalar(AssertSqlSafe(format!("SELECT count(*) FROM documents_document d WHERE d.is_trashed AND {allowed}")))
            .fetch_one(&app.pool)
            .await?;
    let rows: Vec<Row> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT d.id, d.title, d.format, d.presentation, c.name AS category, d.category_id, coalesce(d.trashed_at, d.updated_at) AS at,
            (SELECT count(*) FROM documents_version v WHERE v.document_id = d.id) AS version_count,
            (SELECT coalesce(nullif(u.display_name, ''), u.username) FROM users_user u WHERE u.id =
                (SELECT a.actor_id FROM documents_documentactivity a WHERE a.document_id = d.id AND a.action = 'trashed'
                 ORDER BY a.created_at DESC, a.id DESC LIMIT 1)) AS trashed_by
         FROM documents_document d LEFT JOIN documents_category c ON c.id = d.category_id
         WHERE d.is_trashed AND {allowed} ORDER BY d.trashed_at DESC, d.updated_at DESC, d.id LIMIT $1 OFFSET $2"
    )))
    .bind(PAGE_SIZE)
    .bind((page - 1) * PAGE_SIZE)
    .fetch_all(&app.pool)
    .await?;
    let results = rows.into_iter().map(|row| {
        json!({
            "id": row.id, "title": row.title, "format": row.format, "presentation": row.presentation, "category": row.category,
            "category_id": row.category_id, "trashed_at": web::time(row.at), "version_count": row.version_count, "trashed_by": row.trashed_by,
        })
    });
    web::ok(json!({ "count": count, "page_size": PAGE_SIZE, "results": results.collect::<Vec<_>>() }))
}

/// 鎖住回收桶裡的一份文件，回傳標題。
async fn lock(db: &mut PgConnection, allowed: &str, id: Uuid) -> Result<String, Error> {
    let sql = format!("SELECT d.title FROM documents_document d WHERE d.id = $1 AND d.is_trashed AND {allowed} FOR UPDATE");
    let title = sqlx::query_scalar(AssertSqlSafe(sql)).bind(id).fetch_optional(db).await?;
    title.ok_or(Error::Missing("Document"))
}

pub async fn restore(State(app): State<App>, visit: Visit, Id(id): Id) -> Answer {
    let user = visit.member()?;
    documents::require_editor(&user)?;
    let allowed = documents::allowed_to(&app.pool, &user).await?;
    let mut db = app.pool.begin().await?;
    lock(&mut db, allowed, id).await?;
    sqlx::query("UPDATE documents_document SET is_trashed = false, trashed_at = NULL, updated_at = clock_timestamp() WHERE id = $1")
        .bind(id)
        .execute(&mut *db)
        .await?;
    audit(&mut db, id, user.id, "restored").await?;
    activity::record(&mut db, id, user.id, "restored", None, Value::Null).await?;
    db.commit().await?;
    web::ok(documents::payload(&app, &user, id).await?)
}

/// 資料庫沒有設定連帶刪除，所以每個用到這份文件的表都要自己處理。`$1` 是文件。
const FORGET: &[&str] = &[
    "UPDATE documents_document SET current_version_id = NULL, cover_image_id = NULL WHERE id = $1",
    // 留言，包括回覆
    "UPDATE comments_comment SET reply_to_id = NULL WHERE reply_to_id IN (SELECT id FROM comments_comment WHERE document_id = $1)",
    "DELETE FROM comments_comment WHERE document_id = $1 OR parent_id IN (SELECT id FROM comments_comment WHERE document_id = $1)",
    // 人臉：辨識服務要知道哪些臉不見了
    "INSERT INTO faces_facechange (kind, face_id, created_at) SELECT 'face', f.id, clock_timestamp() FROM faces_face f
        JOIN documents_documentimage i ON i.id = f.image_id WHERE i.document_id = $1",
    "UPDATE faces_person SET cover_face_id = NULL WHERE cover_face_id IN
        (SELECT f.id FROM faces_face f JOIN documents_documentimage i ON i.id = f.image_id WHERE i.document_id = $1)",
    "DELETE FROM faces_facerejection WHERE face_id IN
        (SELECT f.id FROM faces_face f JOIN documents_documentimage i ON i.id = f.image_id WHERE i.document_id = $1)",
    "DELETE FROM faces_face WHERE image_id IN (SELECT id FROM documents_documentimage WHERE document_id = $1)",
    "DELETE FROM faces_imagefacestate WHERE image_id IN (SELECT id FROM documents_documentimage WHERE document_id = $1)",
    // 錯題本、連結本、Telegram
    "DELETE FROM mistakes_mistakeitem WHERE document_id = $1",
    "DELETE FROM linkbooks_linkpreviousurl WHERE item_id IN (SELECT id FROM linkbooks_linkitem WHERE document_id = $1)",
    "DELETE FROM linkbooks_linkitem WHERE document_id = $1",
    "UPDATE linkbooks_linkitem SET group_id = NULL WHERE group_id IN (SELECT id FROM linkbooks_linkgroup WHERE document_id = $1)",
    "DELETE FROM linkbooks_linkgroup WHERE document_id = $1",
    "DELETE FROM linkbooks_linkconnection_books WHERE document_id = $1",
    "UPDATE linkbooks_linkconnection SET default_book_id = NULL WHERE default_book_id = $1",
    // 網頁剪藏
    "DELETE FROM clipper_clippedarticle WHERE document_id = $1",
    "DELETE FROM clipper_clipdraftimage WHERE draft_id IN (SELECT id FROM clipper_clipdraft WHERE document_id = $1)",
    "DELETE FROM clipper_clipdraft WHERE document_id = $1",
    "UPDATE messaging_telegramconfig SET default_album_id = NULL WHERE default_album_id = $1",
    "UPDATE messaging_telegramlink SET current_album_id = NULL WHERE current_album_id = $1",
    "UPDATE messaging_telegramlink SET current_notebook_id = NULL WHERE current_notebook_id = $1",
    // 版本和它們的記錄
    "DELETE FROM documents_versionimage WHERE version_id IN (SELECT id FROM documents_version WHERE document_id = $1)",
    "DELETE FROM documents_versionvideo WHERE version_id IN (SELECT id FROM documents_version WHERE document_id = $1)",
    "DELETE FROM documents_versionlink WHERE version_id IN (SELECT id FROM documents_version WHERE document_id = $1)",
    "DELETE FROM documents_previewticket WHERE version_id IN (SELECT id FROM documents_version WHERE document_id = $1)",
    "DELETE FROM documents_versionrestoreaudit WHERE document_id = $1",
    "DELETE FROM documents_articlepublication WHERE document_id = $1",
    "DELETE FROM documents_featuredarticle WHERE document_id = $1",
    "DELETE FROM documents_articleviewdaily WHERE document_id = $1",
    "DELETE FROM documents_favorite WHERE document_id = $1",
    "DELETE FROM documents_documentview WHERE document_id = $1",
    "DELETE FROM documents_documentactivity WHERE document_id = $1",
    "DELETE FROM documents_document_tags WHERE document_id = $1",
    "DELETE FROM documents_version WHERE document_id = $1",
    "DELETE FROM documents_documentimage WHERE document_id = $1",
    "DELETE FROM documents_documentvideo WHERE document_id = $1",
    "DELETE FROM documents_document WHERE id = $1",
];

/// 永久刪除（只限管理員）：先刪資料，再刪檔案。檔案刪不掉時留下待辦，之後再試。
pub async fn delete(State(app): State<App>, visit: Visit, Id(id): Id, request: Request) -> Answer {
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let title = fields.text("title", Text { most: 240, trim: false, ..Text::required() });
    let confirm = fields.flag("confirm", true);
    fields.done()?;
    let allowed = documents::allowed_to(&app.pool, &user).await?;
    let mut db = app.pool.begin().await?;
    versions::share_files(&mut db).await?;
    let actual = lock(&mut db, allowed, id).await?;
    if confirm != Some(true) || title != Some(actual) {
        return Err(Error::Invalid(json!({ "detail": "請確認永久刪除並輸入完整文件標題。" })));
    }
    audit(&mut db, id, user.id, "permanent").await?;
    sqlx::query("INSERT INTO documents_pendingdocumentdeletion (document_id, created_at) VALUES ($1, clock_timestamp())")
        .bind(id)
        .execute(&mut *db)
        .await?;
    for &sql in FORGET {
        sqlx::query(sql).bind(id).execute(&mut *db).await?;
    }
    db.commit().await?;

    if !finish(&app, id).await? {
        let body = json!({ "detail": "已永久移除文件紀錄，檔案清理等待重試。" });
        return Ok((StatusCode::ACCEPTED, Json(body)).into_response());
    }
    Ok(web::empty(StatusCode::NO_CONTENT))
}

/// 刪掉已經永久刪除的文件的檔案；刪不掉時回傳 false，之後可以再試。
pub async fn finish(app: &App, id: Uuid) -> Result<bool, Error> {
    let mut db = app.pool.begin().await?;
    versions::share_files(&mut db).await?;
    let waiting: Option<Uuid> =
        sqlx::query_scalar("SELECT document_id FROM documents_pendingdocumentdeletion WHERE document_id = $1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *db)
            .await?;
    if waiting.is_some() {
        let root = app.config.documents.clone();
        if let Err(Error::Broken(_)) = files::work(move || Ok(files::remove_document(&root, id)?)).await {
            return Ok(false);
        }
        sqlx::query("DELETE FROM documents_pendingdocumentdeletion WHERE document_id = $1").bind(id).execute(&mut *db).await?;
    }
    db.commit().await?;
    Ok(true)
}
