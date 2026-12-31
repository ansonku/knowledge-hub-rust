//! 文件裡的圖片：上傳、讀取、縮圖、封面，以及清掉沒有人使用的。對應 documents/images.py。
//!
//! 每張圖片屬於一份文件，看得到文件的人才看得到圖片；訪客只看得到已公開版本用到的，以及公開文章的封面。

use std::path::{Path, PathBuf};

use axum::{
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
    response::Response,
};
use chrono::Duration;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, FromRow, types::Json};
use uuid::Uuid;

use crate::{
    App, clipper, covers, django,
    documents::{self, VISIBLE},
    files,
    input::Input,
    pictures, quota,
    site::Site,
    users::User,
    versions, videos,
    visit::Visit,
    web::{self, Answer, Error, Id},
};

const THUMB_WIDTH: u32 = 480;
/// 高解析度螢幕上的一張卡片。
const COVER_WIDTH: u32 = 640;

fn refuse<T>(problem: &str) -> Result<T, Error> {
    Err(Error::Invalid(json!({ "file": problem })))
}

pub fn path_of(app: &App, document: Uuid, image: Uuid, format: &str) -> PathBuf {
    app.config.documents.join(format!("images/{document}/{image}.{format}"))
}

fn thumbs_of(app: &App, document: Uuid) -> PathBuf {
    app.config.documents.join(format!("images/{document}/thumbs"))
}

/// 沒有版本使用的圖片和影片，在最後一次上傳後保留多久。
pub fn grace() -> Duration {
    Duration::hours(24)
}

// ---- 上傳 ----------------------------------------------------------------------------------

#[derive(FromRow)]
pub struct Stored {
    pub id: Uuid,
    format: String,
    width: i32,
    height: i32,
    size: i64,
}

impl Stored {
    fn payload(&self) -> Value {
        json!({
            "id": self.id, "url": format!("/api/images/{}/", self.id), "format": self.format,
            "width": self.width, "height": self.height, "size": self.size,
        })
    }
}

pub async fn upload(State(app): State<App>, visit: Visit, Id(document): Id, request: Request) -> Answer {
    let user = visit.member()?;
    app.limits.images.check(&user.id.to_string()).map_err(Error::Throttled)?;
    documents::require_editor(&user)?;
    let Some(upload) = Input::read(&app, request).await?.file else { return refuse("請選擇圖片。") };
    let (stored, is_new) = add(&app, &user, document, upload).await?;
    collect_occasionally(&app).await;
    uploaded(stored.payload(), is_new)
}

/// 檢查空間和大小，再重新編碼。第二個值是新內容的雜湊值。
pub async fn receive(app: &App, site: &Site, upload: files::Upload) -> Result<(pictures::Picture, String), Error> {
    quota::check_space(app, site, upload.size as i64).await?;
    if upload.size > site.image_mb() as u64 * 1024 * 1024 {
        return refuse(&format!("圖片超過上限 {} MB。", site.image_mb()));
    }
    if upload.size == 0 {
        return refuse("檔案不得為空。");
    }
    let _turn = app.pictures.acquire().await;
    files::work(move || {
        let data = std::fs::read(upload.file.path())?;
        let picture = pictures::reencode(&data).or_else(|problem| refuse(problem.text()))?;
        let sha256 = django::hex(&Sha256::digest(&picture.bytes));
        Ok((picture, sha256))
    })
    .await
}

/// 重新編碼後存進文件；同一張已經有了就沿用，第二個值是 false。
pub async fn add(app: &App, user: &User, document: Uuid, upload: files::Upload) -> Result<(Stored, bool), Error> {
    documents::require(&app.pool, VISIBLE, document).await?;
    let site = Site::current(&app.pool).await?;
    let (picture, sha256) = receive(app, &site, upload).await?;
    let mut db = app.pool.begin().await?;
    // 清理時會鎖住全部檔案，所以不會刪掉正要重複使用的圖片。
    versions::share_files(&mut db).await?;
    let (taken_at, taken_offset) = picture.taken.map_or((None, None), |(at, offset)| (Some(at), offset));
    // 再貼一次會重新計算保留的時間。存下來的內容沒有 EXIF，所以第一次沒有拍攝時間的，這次可能會有。
    let again: Option<Stored> = sqlx::query_as(
        "UPDATE documents_documentimage SET uploaded_at = clock_timestamp(),
            taken_offset = CASE WHEN taken_at IS NULL AND $3::timestamptz IS NOT NULL THEN $4 ELSE taken_offset END,
            taken_at = coalesce(taken_at, $3)
         WHERE document_id = $1 AND sha256 = $2 RETURNING id, format, width, height, size",
    )
    .bind(document)
    .bind(&sha256)
    .bind(taken_at)
    .bind(taken_offset)
    .fetch_optional(&mut *db)
    .await?;
    let (stored, is_new) = match again {
        Some(stored) => (stored, false),
        None => {
            // 先有檔案才有資料，資料就不會指到不存在的檔案。
            let id = Uuid::new_v4();
            let path = path_of(app, document, id, picture.format);
            let (target, bytes) = (path.clone(), picture.bytes);
            let size = bytes.len() as i64;
            files::work(move || Ok(pictures::write(&target, &bytes)?)).await?;
            let added: Option<Stored> = sqlx::query_as(
                "INSERT INTO documents_documentimage (id, document_id, sha256, format, width, height, size, created_by_id, created_at,
                    uploaded_at, taken_at, taken_offset)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, clock_timestamp(), clock_timestamp(), $9, $10)
                 ON CONFLICT (document_id, sha256) DO NOTHING RETURNING id, format, width, height, size",
            )
            .bind(id)
            .bind(document)
            .bind(&sha256)
            .bind(picture.format)
            .bind(picture.width as i32)
            .bind(picture.height as i32)
            .bind(size)
            .bind(user.id)
            .bind(taken_at)
            .bind(taken_offset)
            .fetch_optional(&mut *db)
            .await?;
            match added {
                Some(stored) => (stored, true),
                None => {
                    // 同時有人上傳了同一張。
                    files::remove(vec![path]);
                    let sql = "SELECT id, format, width, height, size FROM documents_documentimage WHERE document_id = $1 AND sha256 = $2";
                    (sqlx::query_as(sql).bind(document).bind(&sha256).fetch_one(&mut *db).await?, false)
                }
            }
        }
    };
    db.commit().await?;
    Ok((stored, is_new))
}

/// 文件的每一張圖片，包括貼上但還沒有儲存的。
pub async fn sizes(State(app): State<App>, Id(document): Id) -> Answer {
    documents::require(&app.pool, VISIBLE, document).await?;
    let rows: Vec<(Uuid, i32, i32)> = sqlx::query_as("SELECT id, width, height FROM documents_documentimage WHERE document_id = $1")
        .bind(document)
        .fetch_all(&app.pool)
        .await?;
    web::ok(Value::Object(rows.into_iter().map(|(id, width, height)| (id.to_string(), json!([width, height]))).collect::<Map<_, _>>()))
}

/// 沒有選封面的相簿會用哪一張圖片。
pub async fn album_cover(State(app): State<App>, Id(document): Id) -> Answer {
    documents::require(&app.pool, VISIBLE, document).await?;
    let text: Option<String> = sqlx::query_scalar(
        "SELECT v.search_text FROM documents_document d LEFT JOIN documents_version v ON v.id = d.current_version_id WHERE d.id = $1",
    )
    .bind(document)
    .fetch_one(&app.pool)
    .await?;
    let found = covers::pictures_in(&app.pool, &[(document, text.unwrap_or_default())]).await?;
    let first = found.get(&document).and_then(|images| images.first());
    let sql = "SELECT id, format, width, height, size FROM documents_documentimage WHERE id = $1";
    let image: Option<Stored> = sqlx::query_as(sql).bind(first).fetch_optional(&app.pool).await?;
    web::ok(json!({ "image": image.map(|image| image.payload()) }))
}

// ---- 讀取 ----------------------------------------------------------------------------------

#[derive(FromRow)]
struct Shown {
    document_id: Uuid,
    format: String,
    width: i32,
    height: i32,
    presentation: String,
    is_trashed: bool,
    is_cover: bool,
    cover_crop: Option<Json<Value>>,
    is_published: bool,
    in_published: bool,
    notebooks_on: bool,
    books_on: bool,
}

/// 不存在和不能看的回應相同，所以不會透露有沒有這張圖片。
async fn find(app: &App, visit: &Visit, id: Uuid) -> Result<Shown, Error> {
    let image: Option<Shown> = sqlx::query_as(
        "SELECT i.document_id, i.format, i.width, i.height, d.presentation, d.is_trashed, d.cover_crop,
            coalesce(d.cover_image_id = i.id, false) AS is_cover,
            EXISTS (SELECT 1 FROM documents_articlepublication p WHERE p.document_id = d.id) AS is_published,
            EXISTS (SELECT 1 FROM documents_articlepublication p JOIN documents_versionimage u ON u.version_id = p.version_id
                    WHERE p.document_id = d.id AND u.image_id = i.id) AS in_published,
            EXISTS (SELECT 1 FROM mistakes_mistakesettings WHERE id = 1 AND enabled) AS notebooks_on,
            EXISTS (SELECT 1 FROM linkbooks_linksettings WHERE id = 1 AND enabled) AS books_on
         FROM documents_documentimage i JOIN documents_document d ON d.id = i.document_id WHERE i.id = $1",
    )
    .bind(id)
    .fetch_optional(&app.pool)
    .await?;
    let image = image.filter(|image| !image.is_trashed).ok_or(Error::NoPage)?;
    let user = visit.user();
    let allowed = match image.presentation.as_str() {
        // 錯題本不會公開；連結本只給管理員。
        "mistakes" => user.is_some() && image.notebooks_on,
        "links" => match user {
            Some(user) => image.books_on && user.acts_as_admin(&app.pool).await?,
            None => false,
        },
        // 公開文章的封面和標題一樣是公開的。
        _ => user.is_some() || (image.is_published && (image.is_cover || image.in_published)),
    };
    if allowed { Ok(image) } else { Err(Error::NoPage) }
}

/// id 對應的內容不會改變，但能不能看會變，所以只讓瀏覽器自己保留一下子。
pub fn brief_cache(response: &mut Response) {
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=600"));
}

async fn send(path: PathBuf, format: &str, name: String) -> Answer {
    let mut response = files::send(&path).await?;
    let kind = match format {
        "png" => "image/png",
        "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        _ => "image/webp",
    };
    brief_cache(&mut response);
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    headers.insert(header::CONTENT_DISPOSITION, HeaderValue::from_str(&format!("inline; filename=\"{name}\"")).expect("只有 ASCII"));
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'; sandbox"));
    Ok(response)
}

pub async fn show(State(app): State<App>, visit: Visit, Id(id): Id) -> Answer {
    let image = find(&app, &visit, id).await?;
    send(path_of(&app, image.document_id, id, &image.format), &image.format, format!("image.{}", image.format)).await
}

/// 大小固定，所以沒有人能要求伺服器做出其他大小。
pub async fn thumbnail(State(app): State<App>, visit: Visit, Id(id): Id) -> Answer {
    let image = find(&app, &visit, id).await?;
    small(&app, (image.document_id, id, &image.format), "", THUMB_WIDTH, None).await
}

/// 文件的封面，只有作者選的那一塊；網址不能要求別的範圍。
pub async fn cover(State(app): State<App>, visit: Visit, Id(id): Id) -> Answer {
    let image = find(&app, &visit, id).await?;
    let crop = image.cover_crop.as_ref().map(|crop| &crop.0).filter(|crop| crop.as_object().is_some_and(|crop| !crop.is_empty()));
    let Some(crop) = crop.filter(|_| image.is_cover) else { return Err(Error::NoPage) };
    let ratio = Site::current(&app.pool).await?.cover_ratio;
    let part = covers::placed(crop, (image.width.into(), image.height.into()), &ratio);
    let kind = format!("cover-{}", covers::crop_key(part, &ratio));
    let (x, y, width) = part;
    let part = (x as u32, y as u32, width as u32, covers::crop_height(width, &ratio) as u32);
    small(&app, (image.document_id, id, &image.format), &kind, COVER_WIDTH, Some(part)).await
}

/// 送出縮小的圖片，第一次要求時才做出來。`kind` 是哪一種裁切，縮圖是空的。
pub async fn small(
    app: &App,
    (document, id, format): (Uuid, Uuid, &str),
    kind: &str,
    most: u32,
    part: Option<(u32, u32, u32, u32)>,
) -> Answer {
    let dot = if kind.is_empty() { "" } else { "." };
    let target = thumbs_of(app, document).join(format!("{id}{dot}{kind}.webp"));
    let name = || "thumbnail.webp".to_string();
    if !target.is_file() {
        let turn = app.pictures.acquire().await;
        let source = path_of(app, document, id, format);
        let (from, kind, to) = (source.clone(), format.to_string(), target.clone());
        let done = files::work(move || Ok(if to.is_file() { Ok(()) } else { pictures::shrink(&from, &kind, &to, most, part) })).await?;
        drop(turn);
        match done {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Err(Error::NoPage),
            Err(error) => {
                // 無法縮小時送出原圖，總比沒有好。
                eprintln!("無法做出圖片 {id} 的縮圖：{error}");
                return send(source, format, name()).await;
            }
            Ok(()) => {}
        }
    }
    send(target, "webp", name()).await
}

/// 換了卡片的形狀後，裁切過的封面都不再使用。
pub fn remove_covers(root: &Path) {
    let list = |folder: PathBuf| std::fs::read_dir(folder).into_iter().flatten().flatten().map(|entry| entry.path());
    let is_cover = |path: &PathBuf| {
        path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.contains(".cover-") && name.ends_with(".webp"))
    };
    files::remove(list(root.join("images")).flat_map(|folder| list(folder.join("thumbs"))).filter(is_cover).collect());
}

// ---- 清理 ----------------------------------------------------------------------------------

/// 上傳才會留下用不到的圖片，所以趁上傳時清理，每小時最多一次。失敗不影響上傳。
pub async fn collect_occasionally(app: &App) {
    if app.limits.cleanups.check("").is_err() {
        return;
    }
    if let Err(error) = collect(app).await {
        eprintln!("清理沒有使用的圖片時失敗：{error}");
    }
    if let Err(error) = videos::collect(app).await {
        eprintln!("清理沒有使用的影片時失敗：{error}");
    }
}

/// 沒有版本、封面或錯題使用，而且在 `$1` 之前上傳的圖片 `i`。
pub const UNUSED: &str = " i.uploaded_at < $1 AND NOT EXISTS (SELECT 1 FROM documents_versionimage u WHERE u.image_id = i.id)
    AND NOT EXISTS (SELECT 1 FROM documents_document d WHERE d.cover_image_id = i.id)
    AND NOT EXISTS (SELECT 1 FROM mistakes_mistakeitem m WHERE m.image_id = i.id) ";

/// 可以清掉的數量和大小，不會真的清。
pub async fn unused(app: &App) -> sqlx::Result<(usize, i64)> {
    let sql = format!("SELECT count(*), coalesce(sum(i.size), 0)::bigint FROM documents_documentimage i WHERE {UNUSED}");
    let (count, size): (i64, i64) = sqlx::query_as(AssertSqlSafe(sql)).bind(chrono::Utc::now() - grace()).fetch_one(&app.pool).await?;
    Ok((count as usize, size))
}

/// 清掉沒有使用的圖片，回傳數量和大小。
pub async fn collect(app: &App) -> sqlx::Result<(usize, i64)> {
    let before = chrono::Utc::now() - grace();
    let mut db = app.pool.begin().await?;
    versions::lock_files(&mut db).await?;
    // 移除滿一天的題目和連結不再保留它們的圖片。
    sqlx::query("DELETE FROM mistakes_mistakeitem WHERE deleted_at <= $1").bind(before).execute(&mut *db).await?;
    sqlx::query("DELETE FROM linkbooks_linkpreviousurl WHERE item_id IN (SELECT id FROM linkbooks_linkitem WHERE deleted_at <= $1)")
        .bind(before)
        .execute(&mut *db)
        .await?;
    let links = sqlx::query("DELETE FROM linkbooks_linkitem WHERE deleted_at <= $1").bind(before).execute(&mut *db).await?;
    if links.rows_affected() > 0 {
        sqlx::query("DELETE FROM linkbooks_linkgroup g WHERE NOT EXISTS (SELECT 1 FROM linkbooks_linkitem i WHERE i.group_id = g.id)")
            .execute(&mut *db)
            .await?;
    }
    let drafts = clipper::purge(&mut db).await?;
    let sql = format!("SELECT i.id, i.document_id, i.format, i.size FROM documents_documentimage i WHERE {UNUSED}");
    let unused: Vec<(Uuid, Uuid, String, i64)> = sqlx::query_as(AssertSqlSafe(sql)).bind(before).fetch_all(&mut *db).await?;
    let ids: Vec<Uuid> = unused.iter().map(|row| row.0).collect();
    if !ids.is_empty() {
        for sql in [
            // 辨識服務要知道哪些臉不見了。
            "INSERT INTO faces_facechange (kind, face_id, created_at) SELECT 'face', id, clock_timestamp() FROM faces_face WHERE image_id = ANY($1)",
            "UPDATE faces_person SET cover_face_id = NULL WHERE cover_face_id IN (SELECT id FROM faces_face WHERE image_id = ANY($1))",
            "DELETE FROM faces_facerejection WHERE face_id IN (SELECT id FROM faces_face WHERE image_id = ANY($1))",
            "DELETE FROM faces_face WHERE image_id = ANY($1)",
            "DELETE FROM faces_imagefacestate WHERE image_id = ANY($1)",
            "DELETE FROM documents_documentimage WHERE id = ANY($1)",
        ] {
            sqlx::query(sql).bind(&ids).execute(&mut *db).await?;
        }
    }
    db.commit().await?;
    clipper::forget_files(app, &drafts);
    let mut paths = Vec::new();
    for (id, document, format, _) in &unused {
        paths.push(path_of(app, *document, *id, format));
        let thumbs = thumbs_of(app, *document);
        // 縮圖和裁切過的封面。人臉的小圖由辨識服務自己管理。
        if let Ok(entries) = std::fs::read_dir(&thumbs) {
            let is_own =
                |name: &str| name == format!("{id}.webp") || (name.starts_with(&format!("{id}.cover-")) && name.ends_with(".webp"));
            paths.extend(entries.flatten().filter(|entry| entry.file_name().to_str().is_some_and(is_own)).map(|entry| entry.path()));
        }
    }
    if !paths.is_empty() {
        files::remove(paths);
        println!("已清掉 {} 張沒有使用的圖片", unused.len());
    }
    Ok((unused.len(), unused.iter().map(|one| one.3).sum()))
}

/// 新上傳的回 201，已經有的回 200。
pub fn uploaded(body: Value, is_new: bool) -> Answer {
    let mut response = web::ok(body)?;
    *response.status_mut() = if is_new { StatusCode::CREATED } else { StatusCode::OK };
    Ok(response)
}
