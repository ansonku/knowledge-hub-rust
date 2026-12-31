//! 網頁剪藏：瀏覽器擴充功能把文章送進來。先送圖片，再送內文，最後一次變成一份文件。對應 clipper/。
//!
//! 收藏的文章是普通的 Markdown 文件，旁邊多一筆記錄寫著它從哪裡來，而且不能公開。

use std::{collections::HashMap, fs, path::PathBuf, sync::LazyLock};

use axum::{
    extract::{FromRequestParts, RawPathParams, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use regex::Regex;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, FromRow, PgConnection};
use uuid::Uuid;

use crate::{
    App, addresses,
    connections::{self, CLIPS, MOST, Tool},
    documents::{self, Changes},
    files, images,
    input::{Input, Table, Text},
    limits::ClockLimiter,
    linkbooks,
    mistakes::Switch,
    oauth, pictures,
    site::Site,
    users::User,
    versions::{self, one_line},
    visit::Visit,
    web::{self, Answer, Error, Id},
};

/// 舊的擴充功能不能再收藏時才提高。
const MIN_VERSION: &str = "0.2.0";
const MAX_IMAGES: i64 = 100;
const MAX_DRAFTS: i64 = 10;
const SWITCH: Switch = Switch { table: "clipper_clipsettings", action: "clipper_settings_updated", name: "clipper" };

fn refuse<T>(name: &str, problem: &str) -> Result<T, Error> {
    Err(Error::Invalid(json!({ name: problem })))
}

pub async fn is_enabled(app: &App) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM clipper_clipsettings WHERE id = 1 AND enabled)").fetch_one(&app.pool).await
}

/// 這份文件是從哪裡收藏的；不是收藏的就沒有。和開關無關，文章一直是別人的。
pub async fn source_of(db: &mut PgConnection, document: Uuid) -> sqlx::Result<Option<Value>> {
    let found: Option<(String, String, Option<NaiveDate>, DateTime<Utc>)> =
        sqlx::query_as("SELECT url, author, published_on, clipped_at FROM clipper_clippedarticle WHERE document_id = $1")
            .bind(document)
            .fetch_optional(db)
            .await?;
    Ok(found.map(|(url, author, published_on, at)| {
        let site = addresses::host_of(&url);
        json!({ "url": url, "site": site, "author": author, "published_on": published_on.map(|day| day.to_string()), "clipped_at": web::time(at) })
    }))
}

// ---- 還沒收藏完的文章 --------------------------------------------------------------------------

/// 保留多久。擴充功能沒有收到回應時可以再問一次，不會多出一份文件。
fn keep_after() -> DateTime<Utc> {
    Utc::now() - Duration::hours(24)
}

fn folder(app: &App, draft: Uuid) -> PathBuf {
    app.config.documents.join(format!("staging/clip-{draft}"))
}

pub fn forget_files(app: &App, drafts: &[Uuid]) {
    for &draft in drafts {
        if let Err(error) = fs::remove_dir_all(folder(app, draft))
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("無法刪除沒收藏完的圖片：{error}");
        }
    }
}

async fn forget(db: &mut PgConnection, drafts: &[Uuid]) -> sqlx::Result<()> {
    if !drafts.is_empty() {
        for sql in ["DELETE FROM clipper_clipdraftimage WHERE draft_id = ANY($1)", "DELETE FROM clipper_clipdraft WHERE id = ANY($1)"] {
            sqlx::query(sql).bind(drafts).execute(&mut *db).await?;
        }
    }
    Ok(())
}

/// 清掉開始超過一天的，不論有沒有變成文件。交易成功後再用 `forget_files` 刪檔案。
pub async fn purge(db: &mut PgConnection) -> sqlx::Result<Vec<Uuid>> {
    let old: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM clipper_clipdraft WHERE created_at <= $1").bind(keep_after()).fetch_all(&mut *db).await?;
    forget(db, &old).await?;
    Ok(old)
}

/// 這個連線開始的一篇，並鎖住它；回傳它變成的文件。
async fn lock(db: &mut PgConnection, connection: Uuid, draft: Uuid) -> Result<Option<Uuid>, Error> {
    let found: Option<Option<Uuid>> =
        sqlx::query_scalar("SELECT document_id FROM clipper_clipdraft WHERE id = $1 AND connection_id = $2 AND created_at > $3 FOR UPDATE")
            .bind(draft)
            .bind(connection)
            .bind(keep_after())
            .fetch_optional(db)
            .await?;
    found.ok_or(Error::NoPage)
}

async fn lock_unfinished(db: &mut PgConnection, connection: Uuid, draft: Uuid) -> Result<(), Error> {
    if lock(db, connection, draft).await?.is_some() { refuse("detail", "這篇文章已經收藏好了。") } else { Ok(()) }
}

/// 用這個網址收藏的最新一份，不算回收桶裡的。
async fn clipped_before(app: &App, db: &mut PgConnection, user: &User, url: &str) -> sqlx::Result<Option<(Value, DateTime<Utc>)>> {
    let visible = documents::visible_to(&app.pool, user).await?;
    let sql = format!(
        "SELECT d.id, d.title, a.clipped_at, c.name FROM clipper_clippedarticle a JOIN documents_document d ON d.id = a.document_id
         LEFT JOIN documents_category c ON c.id = d.category_id
         WHERE a.url_key = $1 AND NOT d.is_trashed AND {visible} ORDER BY a.clipped_at DESC LIMIT 1"
    );
    let found: Option<(Uuid, String, DateTime<Utc>, Option<String>)> =
        sqlx::query_as(AssertSqlSafe(sql)).bind(addresses::key_of(url)).fetch_optional(db).await?;
    Ok(found
        .map(|(id, title, at, category)| (json!({ "id": id, "title": title, "clipped_at": web::time(at), "category_name": category }), at)))
}

// ---- 擴充功能 --------------------------------------------------------------------------------

/// 送出請求的擴充功能。
#[derive(Clone)]
pub struct Caller {
    user: User,
    connection: Tool,
}

impl<S: Send + Sync> FromRequestParts<S> for Caller {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut axum::http::request::Parts, _: &S) -> Result<Self, Error> {
        parts.extensions.get::<Caller>().cloned().ok_or(Error::Broken("這個網址沒有檢查權杖"))
    }
}

impl Caller {
    /// 每個連線每小時的次數。
    fn count(&self, limiter: &ClockLimiter) -> Result<(), Error> {
        if limiter.allows(&self.connection.id.to_string()) {
            return Ok(());
        }
        Err(Error::Status(StatusCode::TOO_MANY_REQUESTS, "一小時內用了太多次，請晚點再試。".into()))
    }
}

async fn admit(app: &App, headers: &HeaderMap) -> Result<Caller, Error> {
    let mut db = app.pool.acquire().await?;
    let connection = oauth::clipper_of(headers, &mut db).await?;
    let user = match &connection {
        Some(connection) => User::find(&app.pool, connection.user_id).await?,
        None => None,
    };
    let (Some(connection), Some(user)) = (connection, user) else {
        let mut response = web::reply(StatusCode::UNAUTHORIZED, json!({ "detail": "需要重新登入。" }));
        response.headers_mut().insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer scope=\"clip\""));
        return Err(response.into());
    };
    if user.must_set_up_mfa(&app.pool).await? {
        return Err(Error::MfaRequired);
    }
    if !is_enabled(app).await? {
        return Err(Error::Denied("網站的網頁剪藏目前是關閉的。".into()));
    }
    connection.note_use(&CLIPS, &mut db).await?;
    Ok(Caller { user, connection })
}

/// 只看擴充功能自己的權杖；瀏覽器的登入在這裡沒有用。
pub async fn gate(State(app): State<App>, request: Request, next: Next) -> Response {
    let (mut parts, body) = request.into_parts();
    let is_id = |raw: &str| Uuid::parse_str(raw).is_ok_and(|id| id.to_string() == raw);
    if let Ok(params) = RawPathParams::from_request_parts(&mut parts, &()).await
        && params.iter().any(|(_, value)| !is_id(value))
    {
        return web::no_such_page();
    }
    let mut request = Request::from_parts(parts, body);
    match admit(&app, request.headers()).await {
        Ok(caller) => {
            request.extensions_mut().insert(caller);
            next.run(request).await
        }
        Err(error) => error.into_response(),
    }
}

/// 收藏之前視窗需要的資料。
pub async fn options(State(app): State<App>, caller: Caller) -> Answer {
    caller.count(&app.limits.clips.reads)?;
    let site = Site::current(&app.pool).await?;
    let categories: Vec<(Uuid, String, Option<Uuid>)> =
        sqlx::query_as("SELECT id, name, parent_id FROM documents_category ORDER BY position, name, id").fetch_all(&app.pool).await?;
    let tags: Vec<(Uuid, String)> = sqlx::query_as("SELECT id, name FROM documents_tag ORDER BY name").fetch_all(&app.pool).await?;
    let categories = categories.iter().map(|(id, name, parent)| json!({ "id": id, "name": name, "parent": parent }));
    let tags = tags.iter().map(|(id, name)| json!({ "id": id, "name": name }));
    web::ok(json!({
        "connection": { "name": caller.connection.name, "expires_at": web::time(caller.connection.expires_at) }, "min_version": MIN_VERSION,
        "site_name": site.name, "categories": categories.collect::<Vec<_>>(), "tags": tags.collect::<Vec<_>>(), "max_images": MAX_IMAGES,
        "image_bytes": site.image_mb() * 1024 * 1024, "markdown_bytes": site.document_mb("md") * 1024 * 1024,
    }))
}

/// 用 POST，正在看的網址才不會留在伺服器的記錄裡。
pub async fn check(State(app): State<App>, caller: Caller, request: Request) -> Answer {
    caller.count(&app.limits.clips.reads)?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let url = fields.text("url", Text { most: 4000, ..Text::required() }).unwrap_or_default();
    fields.done()?;
    let url = linkbooks::address(&url)?;
    let found = clipped_before(&app, &mut *app.pool.acquire().await?, &caller.user, &url).await?;
    web::ok(json!({ "clipped": found.map(|(found, _)| found) }))
}

pub async fn new_draft(State(app): State<App>, caller: Caller) -> Answer {
    caller.count(&app.limits.clips.saves)?;
    let mut db = app.pool.begin().await?;
    let old = purge(&mut db).await?;
    // 鎖住連線，同時開始的才不會超過上限。
    Tool::lock(&CLIPS, &mut db, caller.user.id, caller.connection.id).await?;
    let has_room: bool = sqlx::query_scalar("SELECT count(*) < $2 FROM clipper_clipdraft WHERE connection_id = $1 AND document_id IS NULL")
        .bind(caller.connection.id)
        .bind(MAX_DRAFTS)
        .fetch_one(&mut *db)
        .await?;
    if !has_room {
        return refuse("detail", "還有太多沒收藏完的文章，請先完成或取消。");
    }
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO clipper_clipdraft (id, connection_id, created_at) VALUES ($1, $2, clock_timestamp())")
        .bind(id)
        .bind(caller.connection.id)
        .execute(&mut *db)
        .await?;
    db.commit().await?;
    forget_files(&app, &old);
    documents::created(json!({ "id": id }))
}

pub async fn cancel(State(app): State<App>, caller: Caller, Id(draft): Id) -> Answer {
    caller.count(&app.limits.clips.reads)?;
    let mut db = app.pool.begin().await?;
    // 已經變成文件的，不是擴充功能可以刪的。
    lock_unfinished(&mut db, caller.connection.id, draft).await?;
    forget(&mut db, &[draft]).await?;
    db.commit().await?;
    forget_files(&app, &[draft]);
    Ok(web::empty(StatusCode::NO_CONTENT))
}

pub async fn add_image(State(app): State<App>, caller: Caller, Id(draft): Id, request: Request) -> Answer {
    caller.count(&app.limits.clips.images)?;
    let site = Site::current(&app.pool).await?;
    let Some(upload) = Input::read_up_to(&app, request, site.image_mb() as u64 * 1024 * 1024).await?.file else {
        return refuse("file", "請選擇圖片。");
    };
    lock(&mut *app.pool.acquire().await?, caller.connection.id, draft).await?;
    // 很花時間，所以在鎖住之前做。
    let (picture, sha256) = images::receive(&app, &site, upload).await?;
    let mut db = app.pool.begin().await?;
    lock_unfinished(&mut db, caller.connection.id, draft).await?;
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM clipper_clipdraftimage WHERE draft_id = $1").bind(draft).fetch_one(&mut *db).await?;
    if count >= MAX_IMAGES {
        return refuse("detail", &format!("一篇文章最多 {MAX_IMAGES} 張圖片。"));
    }
    let id = Uuid::new_v4();
    let path = folder(&app, draft).join(format!("{id}.{}", picture.format));
    let (target, bytes) = (path.clone(), picture.bytes);
    let size = bytes.len() as i64;
    files::work(move || Ok(pictures::write(&target, &bytes)?)).await?;
    let added = sqlx::query(
        "INSERT INTO clipper_clipdraftimage (id, draft_id, sha256, format, width, height, size) VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(id)
    .bind(draft)
    .bind(sha256)
    .bind(picture.format)
    .bind(picture.width as i32)
    .bind(picture.height as i32)
    .bind(size)
    .execute(&mut *db)
    .await;
    if let Err(error) = added {
        files::remove(vec![path]);
        return Err(error.into());
    }
    db.commit().await?;
    documents::created(json!({ "id": id }))
}

// ---- 變成文件 --------------------------------------------------------------------------------

struct Article {
    url: String,
    title: String,
    markdown: String,
    changes: Changes,
    author: String,
    published_on: Option<NaiveDate>,
    /// 已經知道收藏過，還要再一份。
    again: bool,
}

impl Article {
    async fn read(app: &App, request: Request) -> Result<Article, Error> {
        let input = Input::read(app, request).await?;
        let mut fields = input.fields();
        let url = fields.text("url", Text { most: 4000, ..Text::required() }).unwrap_or_default();
        let title = fields.text("title", Text { most: 240, ..Text::required() }).unwrap_or_default();
        let markdown = fields.text("markdown", Text { trim: false, ..Text::required() }).unwrap_or_default();
        let category = fields.related(&app.pool, "category", Table::Category, false).await?;
        let tags = fields.related_many(&app.pool, "tags", Table::Tag).await?;
        let author = fields.text("author", Text { most: 100, ..Text::optional() }).unwrap_or_default();
        let published_on = fields.date("published_on");
        let again = fields.flag("again", false).unwrap_or(false);
        fields.done()?;
        let (url, title) = (linkbooks::address(&url)?, one_line(&title));
        if title.is_empty() {
            return refuse("title", "請輸入標題。");
        }
        let changes = Changes { category, tags, ..Changes::default() };
        Ok(Article { url, title, markdown, changes, author: one_line(&author), published_on, again })
    }
}

/// 內文用這個寫法指到先送來的圖片：`![…](clip-image:<id>)`
static PLACE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("clip-image:([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})").expect("固定的規則"));

fn pictures_in(markdown: &str) -> Vec<Uuid> {
    let mut found: Vec<Uuid> = PLACE.captures_iter(markdown).filter_map(|place| Uuid::parse_str(&place[1]).ok()).collect();
    found.sort();
    found.dedup();
    found
}

fn with_pictures(markdown: &str, placed: &HashMap<Uuid, Uuid>) -> String {
    let address = |place: &regex::Captures| {
        let image = Uuid::parse_str(&place[1]).ok().and_then(|id| placed.get(&id));
        image.map_or_else(|| place[0].to_string(), |image| format!("/api/images/{image}/"))
    };
    PLACE.replace_all(markdown, address).trim_matches(crate::text::is_space).to_string()
}

#[derive(FromRow)]
struct Picture {
    id: Uuid,
    sha256: String,
    format: String,
    width: i32,
    height: i32,
    size: i64,
}

/// 把圖片放進文件，回傳每一張變成了哪一張。送了兩次的同一張只留一張。
async fn move_images(
    app: &App,
    db: &mut PgConnection,
    user: &User,
    (draft, document): (Uuid, Uuid),
    pictures: Vec<Picture>,
) -> Result<HashMap<Uuid, Uuid>, Error> {
    let (mut placed, mut known) = (HashMap::new(), HashMap::<String, Uuid>::new());
    for picture in pictures {
        if let Some(&image) = known.get(&picture.sha256) {
            placed.insert(picture.id, image);
            continue;
        }
        let image = Uuid::new_v4();
        let source = folder(app, draft).join(format!("{}.{}", picture.id, picture.format));
        let target = images::path_of(app, document, image, &picture.format);
        files::work(move || match fs::read(source) {
            Ok(content) => Ok(pictures::write(&target, &content)?),
            // 從備份還原的沒有檔案。
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => refuse("detail", "圖片已經不在了，請重新收藏一次。"),
            Err(error) => Err(error.into()),
        })
        .await?;
        sqlx::query(
            "INSERT INTO documents_documentimage (id, document_id, sha256, format, width, height, size, created_by_id, created_at, uploaded_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, clock_timestamp(), clock_timestamp())",
        )
        .bind(image)
        .bind(document)
        .bind(&picture.sha256)
        .bind(&picture.format)
        .bind(picture.width)
        .bind(picture.height)
        .bind(picture.size)
        .bind(user.id)
        .execute(&mut *db)
        .await?;
        placed.insert(picture.id, image);
        known.insert(picture.sha256, image);
    }
    Ok(placed)
}

/// 做出文件 `new`；已經做過就回傳原來那一份。
async fn write(app: &App, db: &mut PgConnection, caller: &Caller, draft: Uuid, article: &Article, new: Uuid) -> Result<Uuid, Error> {
    let user = &caller.user;
    if let Some(document) = lock(db, caller.connection.id, draft).await? {
        return Ok(document);
    }
    if !article.again
        && let Some((mut found, at)) = clipped_before(app, db, user, &article.url).await?
    {
        // Django REST framework 把錯誤裡的值都轉成文字。
        found["clipped_at"] = json!(python_time(at));
        if found["category_name"].is_null() {
            found["category_name"] = json!("None");
        }
        return Err(web::reply(StatusCode::CONFLICT, json!({ "detail": "這個網址收藏過了。", "clipped": found })).into());
    }
    let used = pictures_in(&article.markdown);
    let sql = "SELECT id, sha256, format, width, height, size FROM clipper_clipdraftimage WHERE draft_id = $1 AND id = ANY($2)";
    let pictures: Vec<Picture> = sqlx::query_as(sql).bind(draft).bind(&used).fetch_all(&mut *db).await?;
    if pictures.len() != used.len() {
        return refuse("markdown", "內文用到沒有上傳的圖片。");
    }
    versions::begin_clipped(db, new, user, &article.title, &article.changes).await?;
    let placed = move_images(app, db, user, (draft, new), pictures).await?;
    // 標題在最前面，和在編輯器裡寫的文件一樣。
    let content = format!("# {}\n\n{}\n", article.title, with_pictures(&article.markdown, &placed));
    versions::finish_clipped(app, db, new, user, &article.title, content).await?;
    sqlx::query(
        "INSERT INTO clipper_clippedarticle (document_id, url, url_key, author, published_on, connection_id, clipped_at)
         VALUES ($1, $2, $3, $4, $5, $6, clock_timestamp())",
    )
    .bind(new)
    .bind(&article.url)
    .bind(addresses::key_of(&article.url))
    .bind(&article.author)
    .bind(article.published_on)
    .bind(caller.connection.id)
    .execute(&mut *db)
    .await?;
    sqlx::query("UPDATE clipper_clipdraft SET document_id = $2 WHERE id = $1").bind(draft).bind(new).execute(&mut *db).await?;
    sqlx::query("DELETE FROM clipper_clipdraftimage WHERE draft_id = $1").bind(draft).execute(&mut *db).await?;
    Ok(new)
}

/// Python 的 str(datetime)。
fn python_time(at: DateTime<Utc>) -> String {
    web::time(at).replace('T', " ").replace('Z', "+00:00")
}

async fn save(app: &App, caller: &Caller, draft: Uuid, article: &Article) -> Result<(Uuid, bool), Error> {
    let new = Uuid::new_v4();
    let mut db = app.pool.begin().await?;
    match write(app, &mut db, caller, draft, article, new).await {
        Ok(document) => {
            db.commit().await?;
            if document == new {
                forget_files(app, &[draft]);
            }
            Ok((document, document == new))
        }
        Err(error) => {
            drop(db);
            // 還沒有別人知道這個 id，放好的檔案不屬於任何文件。
            for kind in ["images", "versions"] {
                let _ = fs::remove_dir_all(app.config.documents.join(kind).join(new.to_string()));
            }
            Err(error)
        }
    }
}

pub async fn finish(State(app): State<App>, caller: Caller, Id(draft): Id, request: Request) -> Answer {
    caller.count(&app.limits.clips.reads)?;
    let article = Article::read(&app, request).await?;
    // 擴充功能中途斷線也要做完，才不會留下放到一半的檔案；它可以再問一次結果。
    let work = {
        let app = app.clone();
        tokio::spawn(async move { save(&app, &caller, draft, &article).await })
    };
    let (document, is_new) = work.await.unwrap_or(Err(Error::Broken("收藏文章時發生錯誤")))?;
    let (title, category): (String, Option<String>) = sqlx::query_as(
        "SELECT d.title, c.name FROM documents_document d LEFT JOIN documents_category c ON c.id = d.category_id WHERE d.id = $1",
    )
    .bind(document)
    .fetch_one(&app.pool)
    .await?;
    images::uploaded(json!({ "id": document, "title": title, "category_name": category }), is_new)
}

// ---- 網站上的管理 ------------------------------------------------------------------------------

async fn payload(visit: &Visit) -> Answer {
    let (user, mut db) = (visit.member()?, visit.app.pool.acquire().await?);
    let counts: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT a.connection_id, count(*) FROM clipper_clippedarticle a JOIN clipper_clipconnection k ON k.id = a.connection_id
         WHERE k.user_id = $1 GROUP BY 1",
    )
    .bind(user.id)
    .fetch_all(&mut *db)
    .await?;
    let counts: HashMap<Uuid, i64> = counts.into_iter().collect();
    let tools = Tool::of(&CLIPS, &mut db, user.id).await?;
    let show = |tool: &Tool| {
        json!({
            "id": tool.id, "name": tool.name, "tool": CLIPS.tool_name(&tool.client), "state": tool.state(),
            "articles": counts.get(&tool.id).unwrap_or(&0), "last_used_at": tool.last_used_at.map(web::time),
            "expires_at": web::time(tool.expires_at), "created_at": web::time(tool.created_at),
        })
    };
    web::ok(json!({ "max": MOST, "connections": tools.iter().map(show).collect::<Vec<_>>() }))
}

async fn require_enabled(app: &App) -> Result<(), Error> {
    if is_enabled(app).await? { Ok(()) } else { Err(Error::NoPage) }
}

/// 只有自己的連線。
pub async fn connection_list(State(app): State<App>, visit: Visit) -> Answer {
    require_enabled(&app).await?;
    payload(&visit).await
}

pub async fn stop_connection(State(app): State<App>, visit: Visit, Id(id): Id) -> Answer {
    end(&app, &visit, id, false).await
}

/// 收藏的文章留著，不再屬於任何連線。
pub async fn remove_connection(State(app): State<App>, visit: Visit, Id(id): Id) -> Answer {
    end(&app, &visit, id, true).await
}

async fn end(app: &App, visit: &Visit, id: Uuid, remove: bool) -> Answer {
    require_enabled(app).await?;
    let user = visit.member()?;
    let mut db = app.pool.begin().await?;
    let tool = Tool::lock(&CLIPS, &mut db, user.id, id).await?;
    tool.sign_out(&CLIPS, &mut db).await?;
    connections::note(&CLIPS, &mut db, if remove { "removed" } else { "stopped" }, user.id, &tool.name).await?;
    let mut drafts: Vec<Uuid> = Vec::new();
    if remove {
        drafts = sqlx::query_scalar("SELECT id FROM clipper_clipdraft WHERE connection_id = $1").bind(id).fetch_all(&mut *db).await?;
        forget(&mut db, &drafts).await?;
        for sql in [
            "UPDATE clipper_clippedarticle SET connection_id = NULL WHERE connection_id = $1",
            "DELETE FROM clipper_clipconnection WHERE id = $1",
        ] {
            sqlx::query(sql).bind(id).execute(&mut *db).await?;
        }
    }
    db.commit().await?;
    forget_files(app, &drafts);
    payload(visit).await
}

pub async fn settings(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    SWITCH.handle(&app, &visit, request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_get_their_address_in_the_document() {
        let (a, b, new) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        let text = format!("\n![x](clip-image:{a}) clip-image:{a} ![y](clip-image:{b}) clip-image:none \n");
        assert_eq!(pictures_in(&text), [a, b]);
        let placed = HashMap::from([(a, new), (b, new)]);
        let address = format!("/api/images/{new}/");
        assert_eq!(with_pictures(&text, &placed), format!("![x]({address}) {address} ![y]({address}) clip-image:none"));
    }
}
