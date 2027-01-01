//! 文件的版本：上傳、編輯、還原、刪除、下載。

use axum::{
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
};
use chrono::{DateTime, Utc};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, FromRow, PgConnection, types::Json};
use uuid::Uuid;

use crate::{
    App, activity,
    documents::{self, Changes, VISIBLE},
    files::{self, Staged, Upload},
    input::{self, Fields, Input, Text},
    links, notices, quota,
    reading_copy::reading_copy,
    site::Site,
    text,
    users::{Role, User},
    visit::Visit,
    web::{self, Answer, Error, Id, Ids},
};

const COLUMNS: &str =
    "v.number, v.filename, v.sha256, v.size, v.page_count, v.note, v.created_at, v.source, v.created_by_id, v.restored_from_id,
    v.restored_from_number, coalesce(nullif(u.display_name, ''), u.username) AS author";

/// 一個版本的說明；LEFT JOIN 可能沒有，所以都可以是空的。
#[derive(FromRow)]
pub struct Optional {
    number: Option<i32>,
    filename: Option<String>,
    sha256: Option<String>,
    size: Option<i64>,
    page_count: Option<i32>,
    note: Option<String>,
    created_at: Option<DateTime<Utc>>,
    source: Option<String>,
    created_by_id: Option<Uuid>,
    author: Option<String>,
    restored_from_id: Option<Uuid>,
    restored_from_number: Option<i32>,
}

impl Optional {
    pub fn payload(&self, app: &App, id: Uuid) -> Option<Value> {
        let created_at = web::local_time(app, self.created_at?);
        Some(json!({
            "id": id, "number": self.number, "filename": self.filename, "sha256": self.sha256, "size": self.size,
            "page_count": self.page_count, "note": self.note, "created_at": created_at, "source": self.source, "created_by": self.created_by_id, "author": self.author,
            "restored_from": self.restored_from_id, "restored_from_number": self.restored_from_number,
        }))
    }
}

#[derive(FromRow)]
struct Row {
    id: Uuid,
    #[sqlx(flatten)]
    version: Optional,
}

/// 檔案的位置和核對用的資料。
#[derive(FromRow)]
pub struct Stored {
    pub id: Uuid,
    pub number: i32,
    pub path: String,
    pub filename: String,
    pub sha256: String,
    pub size: i64,
    pub format: String,
}

impl Stored {
    /// 成員看得到的一個版本。
    async fn find(app: &App, document: Uuid, version: Uuid) -> Result<Stored, Error> {
        let sql = format!(
            "SELECT v.id, v.number, v.path, v.filename, v.sha256, v.size, d.format FROM documents_version v
             JOIN documents_document d ON d.id = v.document_id WHERE v.id = $1 AND d.id = $2 AND NOT d.is_trashed AND {VISIBLE}"
        );
        let found = sqlx::query_as(AssertSqlSafe(sql)).bind(version).bind(document).fetch_optional(&app.pool).await?;
        found.ok_or(Error::Missing("Version"))
    }
}

// ---- 寫入 ----------------------------------------------------------------------------------

/// 上傳的共用欄位。
pub struct UploadForm {
    note: String,
    force: bool,
    base: Option<Uuid>,
}

impl UploadForm {
    pub fn read(input: &Input, fields: &mut Fields, is_edit: bool) -> UploadForm {
        input.check_file(fields);
        UploadForm {
            note: fields.text("note", Text { most: 500, ..Text::optional() }).unwrap_or_default(),
            force: fields.flag("force", false).unwrap_or(false),
            base: if is_edit { fields.id("base_version", true) } else { None },
        }
    }
}

fn conflict(text: &str) -> Error {
    Error::Status(StatusCode::CONFLICT, text.into())
}

fn duplicate() -> Error {
    conflict("內容重複，請確認是否仍要儲存。")
}

fn outdated() -> Error {
    conflict("文件已有新版本。請保留草稿並重新載入最新版本。")
}

fn refuse<T>(name: &str, problem: &str) -> Result<T, Error> {
    Err(Error::Invalid(json!({ name: problem })))
}

/// 檢查檔案種類、權限、大小和空間，然後計算內容。
async fn accept(app: &App, user: &User, form: &UploadForm, file: Option<Upload>) -> Result<(Staged, String, String), Error> {
    let Some(upload) = file else { return Err(Error::Broken("沒有檔案")) };
    let name = upload.name.clone();
    let suffix = files::split_name(&name).1.to_lowercase();
    let format = match suffix.as_str() {
        ".md" => "md",
        ".html" => "html",
        ".pdf" => "pdf",
        _ => return refuse("file", "只接受 .md、.html 或 .pdf 檔案。"),
    };
    if format != "md" {
        if user.role != Role::Admin {
            let body = match format {
                "pdf" => json!({ "detail": "PDF 文件只限管理員上傳。", "pdf_admin_only": "True" }),
                _ => json!({ "detail": "HTML 文件只限管理員上傳。", "html_admin_only": "True" }),
            };
            return Err(axum::response::IntoResponse::into_response((StatusCode::FORBIDDEN, axum::Json(body))).into());
        }
        if user.must_set_up_mfa(&app.pool).await? {
            return Err(Error::MfaRequired);
        }
    }
    let site = Site::current(&app.pool).await?;
    let most = site.document_mb(format);
    if upload.size > most as u64 * 1024 * 1024 {
        let kind = if format == "md" { "Markdown".into() } else { format.to_uppercase() };
        return refuse("file", &format!("{kind} 文件超過上限 {most} MB。"));
    }
    if form.base.is_none() {
        quota::check_space(app, &site, upload.size as i64).await?;
    }
    let staged = files::work(move || Staged::from_upload(upload, format)).await?;
    Ok((staged, name, format.into()))
}

/// 檢查儲存空間時會鎖住全部檔案；其他時候大家可以同時寫，只有相同的內容要排隊。
pub async fn share_files(db: &mut PgConnection) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtext('knowledge-hub:document-files'), 0)").execute(db).await.map(drop)
}

/// 清理檔案時用：等其他人寫完，並擋住新的寫入。
pub async fn lock_files(db: &mut PgConnection) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('knowledge-hub:document-files'), 0)").execute(db).await.map(drop)
}

async fn lock_content(db: &mut PgConnection, sha256: &str) -> sqlx::Result<()> {
    share_files(db).await?;
    let key = u64::from_str_radix(&sha256[..16], 16).unwrap_or(0) as i64;
    sqlx::query("SELECT pg_advisory_xact_lock($1)").bind(key).execute(db).await.map(drop)
}

async fn insert_document(
    db: &mut PgConnection,
    id: Uuid,
    user: &User,
    title: &str,
    format: &str,
    presentation: &str,
    changes: &Changes,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO documents_document (id, title, format, category_id, created_by_id, is_trashed, created_at, updated_at,
            presentation, html_mode, gallery_layout, comments_enabled)
         VALUES ($1, $2, $3, $4, $5, false, clock_timestamp(), clock_timestamp(), $6, 'static', '', true)",
    )
    .bind(id)
    .bind(title)
    .bind(format)
    .bind(changes.category.flatten())
    .bind(user.id)
    .bind(presentation)
    .execute(&mut *db)
    .await?;
    notices::document_created(db, id).await?;
    documents::set_tags(db, id, changes.tags.as_deref().unwrap_or(&[])).await
}

struct New<'a> {
    document: Uuid,
    number: i32,
    format: &'a str,
    filename: &'a str,
    note: &'a str,
    source: &'a str,
    /// 還原自哪個版本。
    from: Option<(Uuid, i32)>,
}

/// 存成新版本，並設為目前版本。
async fn publish(app: &App, db: &mut PgConnection, user: &User, staged: Staged, new: New<'_>) -> Result<Uuid, Error> {
    let id = Uuid::new_v4();
    let (root, document) = (app.config.documents.clone(), new.document);
    let (staged, path) = files::work(move || staged.publish(&root, document, id).map(|path| (staged, path)).map_err(Error::from)).await?;
    sqlx::query(
        "INSERT INTO documents_version (id, document_id, number, path, filename, sha256, size, note, created_by_id, source,
            restored_from_id, restored_from_number, search_text, page_count, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, clock_timestamp())",
    )
    .bind(id)
    .bind(document)
    .bind(new.number)
    .bind(path)
    .bind(new.filename)
    .bind(&staged.sha256)
    .bind(staged.size)
    .bind(new.note)
    .bind(user.id)
    .bind(new.source)
    .bind(new.from.map(|from| from.0))
    .bind(new.from.map(|from| from.1))
    .bind(&staged.search_text)
    .bind(staged.page_count)
    .execute(&mut *db)
    .await?;
    sqlx::query("UPDATE documents_document SET current_version_id = $2, updated_at = clock_timestamp() WHERE id = $1")
        .bind(document)
        .bind(id)
        .execute(&mut *db)
        .await?;
    if new.format == "md" {
        links::record(app, db, document, id, &staged.text).await?;
    }
    let action = match new.source {
        _ if new.number == 1 => "created",
        "markdown_edit" => "edited",
        "restore" => "restored_version",
        _ => "uploaded",
    };
    let detail = json!({ "note": new.note, "restored_from": new.from.map(|from| from.1) });
    activity::record(db, document, user.id, action, Some(new.number), detail).await?;
    Ok(id)
}

pub async fn add_document(app: &App, user: &User, changes: Changes, form: UploadForm, input: Input) -> Result<Uuid, Error> {
    let (staged, filename, format) = accept(app, user, &form, input.file).await?;
    let visible = documents::visible_to(&app.pool, user).await?;
    let mut db = app.pool.begin().await?;
    lock_content(&mut db, &staged.sha256).await?;
    let sql = format!(
        "SELECT EXISTS (SELECT 1 FROM documents_version v JOIN documents_document d ON d.id = v.document_id
         WHERE v.sha256 = $1 AND NOT d.is_trashed AND {visible})"
    );
    let exists: bool = sqlx::query_scalar(AssertSqlSafe(sql)).bind(&staged.sha256).fetch_one(&mut *db).await?;
    if exists && !form.force {
        return Err(duplicate());
    }
    let title: String = changes.title.clone().unwrap_or_else(|| files::split_name(&filename).0.chars().take(240).collect());
    let document = Uuid::new_v4();
    insert_document(&mut db, document, user, &title, &format, "article", &changes).await?;
    let new = New { document, number: 1, format: &format, filename: &filename, note: &form.note, source: "upload", from: None };
    publish(app, &mut db, user, staged, new).await?;
    db.commit().await?;
    Ok(document)
}

/// 下載時的檔名：去掉 Windows 不接受的字元。
fn markdown_filename(title: &str) -> String {
    let name: String = title.chars().map(|c| if c.is_ascii_control() || "/\\:*?\"<>|".contains(c) { ' ' } else { c }).collect();
    let name = name.split(text::is_space).filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ");
    let name: String = name.trim_matches([' ', '.']).chars().take(200).collect();
    format!("{}.md", if name.is_empty() { "document" } else { &name })
}

/// Python 的 " ".join(text.split())。
pub fn one_line(value: &str) -> String {
    value.split(text::is_space).filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ")
}

/// 收藏的文章先有文件才放圖片，最後才有內文：開始。
pub async fn begin_clipped(db: &mut PgConnection, id: Uuid, user: &User, title: &str, changes: &Changes) -> sqlx::Result<()> {
    insert_document(db, id, user, title, "md", "article", changes).await?;
    share_files(db).await
}

/// 同上：存成第一版。
pub async fn finish_clipped(
    app: &App,
    db: &mut PgConnection,
    document: Uuid,
    user: &User,
    title: &str,
    content: String,
) -> Result<(), Error> {
    let site = Site::current(&app.pool).await?;
    let most = site.document_mb("md");
    if content.len() as u64 > most as u64 * 1024 * 1024 {
        return refuse("markdown", &format!("Markdown 文件超過上限 {most} MB。"));
    }
    quota::check_space(app, &site, content.len() as i64).await?;
    let root = app.config.documents.clone();
    let staged = files::work(move || Staged::from_bytes(&root, content.as_bytes(), "md")).await?;
    lock_content(db, &staged.sha256).await?;
    let filename = markdown_filename(title);
    let new = New { document, number: 1, format: "md", filename: &filename, note: "", source: "clip", from: None };
    publish(app, db, user, staged, new).await.map(drop)
}

/// `presentation` 是哪一種文件：文章、錯題本或連結本。
pub async fn create_markdown(app: &App, user: &User, changes: Changes, presentation: &str) -> Result<Uuid, Error> {
    let mut db = app.pool.begin().await?;
    let document = create_markdown_in(app, &mut db, user, changes, presentation).await?;
    db.commit().await?;
    Ok(document)
}

/// 同上，和其他改變一起成功或都不做。
pub async fn create_markdown_in(
    app: &App,
    db: &mut PgConnection,
    user: &User,
    changes: Changes,
    presentation: &str,
) -> Result<Uuid, Error> {
    let title = one_line(changes.title.as_deref().unwrap_or(""));
    if title.is_empty() {
        return refuse("title", "請輸入標題。");
    }
    let (root, content) = (app.config.documents.clone(), format!("# {title}\n\n"));
    let staged = files::work(move || Staged::from_bytes(&root, content.as_bytes(), "md")).await?;
    lock_content(db, &staged.sha256).await?;
    let document = Uuid::new_v4();
    insert_document(db, document, user, &title, "md", presentation, &changes).await?;
    let filename = markdown_filename(&title);
    let new = New { document, number: 1, format: "md", filename: &filename, note: "", source: "create", from: None };
    publish(app, db, user, staged, new).await?;
    Ok(document)
}

/// 鎖住文件，回傳格式和目前的版本。
async fn lock_current(db: &mut PgConnection, document: Uuid) -> Result<Stored, Error> {
    documents::lock(db, VISIBLE, document).await?;
    let (presentation, current): (String, Option<Stored>) = (
        sqlx::query_scalar("SELECT presentation FROM documents_document WHERE id = $1").bind(document).fetch_one(&mut *db).await?,
        sqlx::query_as(
            "SELECT v.id, v.number, v.path, v.filename, v.sha256, v.size, d.format FROM documents_document d
             JOIN documents_version v ON v.id = d.current_version_id WHERE d.id = $1",
        )
        .bind(document)
        .fetch_optional(&mut *db)
        .await?,
    );
    if presentation == "mistakes" {
        return refuse("file", "錯題本不能編輯內文或上傳新版本。");
    }
    current.ok_or(Error::Broken("文件沒有目前的版本"))
}

async fn add_version(
    app: &App,
    db: &mut PgConnection,
    user: &User,
    document: Uuid,
    form: UploadForm,
    file: Option<Upload>,
) -> Result<(), Error> {
    let (staged, mut filename, format) = accept(app, user, &form, file).await?;
    lock_content(db, &staged.sha256).await?;
    let current = lock_current(db, document).await?;
    if current.format != format {
        return refuse("file", "新版本必須維持原始文件格式。");
    }
    if let Some(base) = form.base {
        if format != "md" {
            return refuse("file", "只支援編輯 Markdown 文件。");
        }
        if current.id != base {
            return Err(outdated());
        }
        filename = current.filename;
    }
    if current.sha256 == staged.sha256 && !form.force {
        return Err(duplicate());
    }
    let source = if form.base.is_some() { "markdown_edit" } else { "upload" };
    let new = New { document, number: current.number + 1, format: &format, filename: &filename, note: &form.note, source, from: None };
    publish(app, db, user, staged, new).await?;
    Ok(())
}

/// 由程式改寫目前的內文，存成新版本；`change` 回傳 None 就不存。剛好有人先存了新版本時，用新的內文再試。
pub async fn rewrite(
    app: &App,
    db: &mut PgConnection,
    user: &User,
    document: Uuid,
    note: &str,
    change: impl Fn(&str) -> Option<String>,
) -> Result<(), Error> {
    let mut tries = 3;
    loop {
        let current: Stored = sqlx::query_as(
            "SELECT v.id, v.number, v.path, v.filename, v.sha256, v.size, d.format FROM documents_document d
             JOIN documents_version v ON v.id = d.current_version_id WHERE d.id = $1",
        )
        .bind(document)
        .fetch_one(&mut *db)
        .await?;
        let (base, name) = (current.id, current.filename.clone());
        let Some(content) = change(&body(app, document, current).await?.0) else { return Ok(()) };
        let file = Upload::of(app, name, content.into_bytes()).await?;
        let form = UploadForm { note: note.into(), force: true, base: Some(base) };
        tries -= 1;
        match add_version(app, db, user, document, form, Some(file)).await {
            Err(Error::Status(StatusCode::CONFLICT, _)) if tries > 0 => {}
            done => return done,
        }
    }
}

async fn receive(app: &App, visit: &Visit, document: Uuid, request: Request, is_edit: bool) -> Answer {
    let user = visit.member()?;
    documents::require_editor(&user)?;
    let input = Input::read(app, request).await?;
    let mut fields = input.fields();
    let form = UploadForm::read(&input, &mut fields, is_edit);
    fields.done()?;
    let mut db = app.pool.begin().await?;
    add_version(app, &mut db, &user, document, form, input.file).await?;
    db.commit().await?;
    documents::created(documents::payload(app, &user, document).await?)
}

pub async fn upload(State(app): State<App>, visit: Visit, Id(document): Id, request: Request) -> Answer {
    receive(&app, &visit, document, request, false).await
}

pub async fn edit(State(app): State<App>, visit: Visit, Id(document): Id, request: Request) -> Answer {
    receive(&app, &visit, document, request, true).await
}

/// 編輯的網址不能用 GET 開啟。
pub async fn edit_page() -> Response {
    let mut response = web::empty(StatusCode::METHOD_NOT_ALLOWED);
    response.headers_mut().insert(header::ALLOW, HeaderValue::from_static("GET, POST, OPTIONS"));
    response
}

/// 把舊版本的內容存成新版本。
pub async fn restore(State(app): State<App>, visit: Visit, Ids(document, version): Ids, request: Request) -> Answer {
    let user = visit.member()?;
    documents::require_editor(&user)?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let base = fields.id("base_version", true);
    let note = fields.text("note", Text { most: 500, ..Text::optional() }).unwrap_or_default();
    fields.done()?;
    let old: Option<Stored> = sqlx::query_as(
        "SELECT v.id, v.number, v.path, v.filename, v.sha256, v.size, d.format FROM documents_version v
         JOIN documents_document d ON d.id = v.document_id WHERE v.id = $1 AND d.id = $2 AND NOT d.is_trashed",
    )
    .bind(version)
    .bind(document)
    .fetch_optional(&app.pool)
    .await?;
    let old = old.ok_or(Error::Missing("Version"))?;
    let known: Option<(String, i32)> = sqlx::query_as(
        "SELECT search_text, page_count FROM documents_version WHERE id = $1 AND search_text IS NOT NULL AND page_count IS NOT NULL",
    )
    .bind(version)
    .fetch_optional(&app.pool)
    .await?;
    let (root, path, format, size) = (app.config.documents.clone(), old.path.clone(), old.format.clone(), old.size);
    let staged = files::work(move || {
        let content = files::read_version(&root, document, version, &path)?;
        if content.len() as i64 > size {
            return refuse("file", "檔案超過大小上限。");
        }
        match known {
            Some((text, pages)) if format == "pdf" => Staged::known_pdf(&root, &content, text, pages),
            _ => Staged::from_bytes(&root, &content, &format),
        }
    })
    .await?;
    if staged.sha256 != old.sha256 || staged.size != old.size {
        return refuse("detail", "舊版檔案完整性檢查失敗。");
    }
    let mut db = app.pool.begin().await?;
    lock_content(&mut db, &staged.sha256).await?;
    let previous = lock_current(&mut db, document).await?;
    if Some(previous.id) != base {
        return Err(outdated());
    }
    if previous.id == old.id {
        return refuse("detail", "選擇一個舊版才能還原。");
    }
    let number = previous.number + 1;
    let from = Some((old.id, old.number));
    let new = New { document, number, format: &old.format, filename: &old.filename, note: &note, source: "restore", from };
    let new = publish(&app, &mut db, &user, staged, new).await?;
    sqlx::query(
        "INSERT INTO documents_versionrestoreaudit (document_id, actor_id, restored_from_id, previous_version_id, new_version_id,
            restored_from_number, previous_number, new_number, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, clock_timestamp())",
    )
    .bind(document)
    .bind(user.id)
    .bind(old.id)
    .bind(previous.id)
    .bind(new)
    .bind(old.number)
    .bind(previous.number)
    .bind(number)
    .execute(&mut *db)
    .await?;
    db.commit().await?;
    documents::created(documents::payload(&app, &user, document).await?)
}

/// 永久刪除一個舊版本（只限管理員）。編號不會重新使用，歷史會留下它的位置。
pub async fn delete(State(app): State<App>, visit: Visit, Ids(document, version): Ids, request: Request) -> Answer {
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let number = fields.number("number", Some((1, i64::MAX)), false);
    let reason = fields.text("reason", Text { most: 200, ..Text::optional() }).unwrap_or_default();
    fields.done()?;
    let mut db = app.pool.begin().await?;
    share_files(&mut db).await?;
    documents::lock(&mut db, VISIBLE, document).await?;
    let found: Option<(i32, String, bool, bool)> = sqlx::query_as(
        "SELECT v.number, v.path, coalesce(d.current_version_id = v.id, false),
            EXISTS (SELECT 1 FROM documents_articlepublication p WHERE p.document_id = d.id AND p.version_id = v.id)
         FROM documents_version v JOIN documents_document d ON d.id = v.document_id WHERE v.id = $1 AND d.id = $2",
    )
    .bind(version)
    .bind(document)
    .fetch_optional(&mut *db)
    .await?;
    let (actual, path, is_current, is_public) = found.ok_or(Error::Missing("Version"))?;
    if number != Some(actual.into()) {
        return refuse("number", &format!("版本號不符，請輸入 v{actual} 確認。"));
    }
    if is_current {
        return refuse("detail", "目前版本不能刪除。請先用其他版本還原，再刪除這個版本。");
    }
    if is_public {
        return refuse("detail", "公開中的版本不能刪除。請先改發布其他版本或下架。");
    }
    if path != files::version_path(document, version) {
        return refuse("detail", "版本檔案位置不正確，請聯絡管理員檢查。");
    }
    for sql in [
        "UPDATE documents_version SET restored_from_id = NULL WHERE restored_from_id = $1",
        "UPDATE documents_versionrestoreaudit SET restored_from_id = NULL WHERE restored_from_id = $1",
        "UPDATE documents_versionrestoreaudit SET previous_version_id = NULL WHERE previous_version_id = $1",
        "UPDATE documents_versionrestoreaudit SET new_version_id = NULL WHERE new_version_id = $1",
        "DELETE FROM documents_previewticket WHERE version_id = $1",
        "DELETE FROM documents_versionimage WHERE version_id = $1",
        "DELETE FROM documents_versionvideo WHERE version_id = $1",
        "DELETE FROM documents_versionlink WHERE version_id = $1",
        "DELETE FROM documents_version WHERE id = $1",
    ] {
        sqlx::query(sql).bind(version).execute(&mut *db).await?;
    }
    activity::record(&mut db, document, user.id, "version_deleted", Some(actual), json!({ "reason": reason })).await?;
    db.commit().await?;
    let file = app.config.documents.join(path);
    if let Err(error) = std::fs::remove_file(&file).and_then(|()| file.parent().map_or(Ok(()), files::sync)) {
        eprintln!("無法刪除舊版本的檔案：{error}");
    }
    Ok(web::empty(StatusCode::NO_CONTENT))
}

// ---- 讀取 ----------------------------------------------------------------------------------

/// 編號、什麼時候、誰刪的、原因。
type Deleted = (Option<i32>, DateTime<Utc>, Option<String>, Json<Value>);

pub async fn history(State(app): State<App>, visit: Visit, Id(document): Id) -> Answer {
    let pool = &app.pool;
    documents::require(pool, VISIBLE, document).await?;
    let current: Option<Uuid> =
        sqlx::query_scalar("SELECT current_version_id FROM documents_document WHERE id = $1").bind(document).fetch_one(pool).await?;
    let page = input::page(&visit.query(), 1_000_000)?;
    let size = documents::PAGE_SIZE;
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM documents_version WHERE document_id = $1").bind(document).fetch_one(pool).await?;
    let rows: Vec<Row> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT v.id, {COLUMNS} FROM documents_version v LEFT JOIN users_user u ON u.id = v.created_by_id
         WHERE v.document_id = $1 ORDER BY v.number DESC LIMIT $2 OFFSET $3"
    )))
    .bind(document)
    .bind(size)
    .bind((page - 1) * size)
    .fetch_all(pool)
    .await?;
    let deleted: Vec<Deleted> = sqlx::query_as(
        "SELECT a.version_number, a.created_at, coalesce(nullif(u.display_name, ''), u.username), a.detail
         FROM documents_documentactivity a LEFT JOIN users_user u ON u.id = a.actor_id
         WHERE a.document_id = $1 AND a.action = 'version_deleted' ORDER BY a.version_number DESC",
    )
    .bind(document)
    .fetch_all(pool)
    .await?;
    let deleted = deleted.into_iter().map(|(number, at, by, detail)| {
        json!({ "number": number, "deleted_at": web::time(at), "deleted_by": by, "reason": detail.0.get("reason").cloned().unwrap_or(json!("")) })
    });
    web::ok(json!({
        "current": current, "count": count, "page_size": size,
        "results": rows.iter().filter_map(|row| row.version.payload(&app, row.id)).collect::<Vec<_>>(),
        "deleted": deleted.collect::<Vec<_>>(),
    }))
}

pub async fn show(State(app): State<App>, Ids(document, version): Ids) -> Answer {
    Stored::find(&app, document, version).await?;
    let row: Row = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT v.id, {COLUMNS} FROM documents_version v LEFT JOIN users_user u ON u.id = v.created_by_id WHERE v.id = $1"
    )))
    .bind(version)
    .fetch_one(&app.pool)
    .await?;
    web::ok(row.version.payload(&app, row.id).unwrap_or_default())
}

/// 檢查過內容的一個版本：文字、可以搜尋的文字。HTML 是沒有程式碼的閱讀版。
pub async fn body(app: &App, document: Uuid, version: Stored) -> Result<(String, String), Error> {
    let root = app.config.documents.clone();
    files::work(move || {
        let mut body = files::checked_text(&root, document, version.id, &version.path, &version.sha256)?;
        if version.format == "html" {
            body = reading_copy(&body);
        }
        let search_text = files::searchable(&body, &version.format);
        Ok((body, search_text))
    })
    .await
}

pub async fn reading(State(app): State<App>, Ids(document, version): Ids) -> Answer {
    let found = Stored::find(&app, document, version).await?;
    if found.format != "html" {
        return Err(Error::Missing("Version"));
    }
    web::ok(json!({ "body": body(&app, document, found).await?.0 }))
}

/// 下載原始檔案，可以只要一部分（PDF 閱讀器只拿要顯示的）。瀏覽器不會打開它。
async fn attachment(app: &App, visit: &Visit, document: Uuid, version: &Stored) -> Answer {
    if version.path != files::version_path(document, version.id) {
        return Err(Error::NoPage);
    }
    let mut response = files::send_part(&app.config.documents.join(&version.path), &visit.headers, &version.sha256).await?;
    let is_outside = response.status() == StatusCode::RANGE_NOT_SATISFIABLE;
    let headers: &mut HeaderMap = response.headers_mut();
    if is_outside {
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    } else {
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
        headers.insert(header::CONTENT_DISPOSITION, HeaderValue::from_str(&disposition(&version.filename)).expect("只有 ASCII"));
    }
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("sandbox; default-src 'none'"));
    Ok(response)
}

/// Django 的 content_disposition_header。
fn disposition(filename: &str) -> String {
    const PLAIN: &AsciiSet = &NON_ALPHANUMERIC.remove(b'_').remove(b'.').remove(b'-').remove(b'~').remove(b'/');
    if filename.is_empty() {
        "attachment".into()
    } else if filename.bytes().all(|b| b == b'\t' || (b' '..=b'~').contains(&b)) {
        format!("attachment; filename=\"{}\"", filename.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        format!("attachment; filename*=utf-8''{}", utf8_percent_encode(filename, PLAIN))
    }
}

pub async fn download_current(State(app): State<App>, visit: Visit, Id(document): Id) -> Answer {
    documents::require(&app.pool, VISIBLE, document).await?;
    let current: Option<Uuid> =
        sqlx::query_scalar("SELECT current_version_id FROM documents_document WHERE id = $1").bind(document).fetch_one(&app.pool).await?;
    let current = current.ok_or(Error::NoPage)?;
    let query = visit.query();
    if query.get("version").is_some_and(|asked| !asked.is_empty() && asked != current.to_string()) {
        return Err(conflict("文件已有新版本，請重新載入。"));
    }
    attachment(&app, &visit, document, &Stored::find(&app, document, current).await?).await
}

pub async fn download(State(app): State<App>, visit: Visit, Ids(document, version): Ids) -> Answer {
    attachment(&app, &visit, document, &Stored::find(&app, document, version).await?).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_names_follow_django() {
        assert_eq!(disposition("a \"b\".md"), "attachment; filename=\"a \\\"b\\\".md\"");
        assert_eq!(disposition("報告 1.md"), "attachment; filename*=utf-8''%E5%A0%B1%E5%91%8A%201.md");
    }

    #[test]
    fn written_documents_get_a_safe_name() {
        assert_eq!(markdown_filename(" .a/b: 第 1 章?. "), "a b 第 1 章.md");
        assert_eq!(markdown_filename("///"), "document.md");
    }
}
