//! 文件裡的影片。規則和圖片相同，但內容照原樣保存，只收 MP4 和 WebM。對應 documents/videos.py。
//!
//! 這裡不送出影片的內容：確認可以看之後回 X-Accel-Redirect，由 Nginx 送出並處理跳播（Range）。
//! Nginx 只能讀 videos/，所以資料夾和檔案要讓共用的群組可以讀。

use std::{
    fs::{self, File, Permissions},
    io::{self, Read},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use axum::{
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
};
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    App, django,
    documents::{self, VISIBLE},
    files,
    images::{self, brief_cache, grace},
    input::Input,
    quota,
    site::Site,
    versions,
    visit::Visit,
    web::{self, Answer, Error, Id},
};

const UNSUPPORTED: &str = "只接受 MP4 或 WebM 影片。其他格式（例如 iPhone 的 .mov）請先轉成 MP4（H.264）。";

fn refuse<T>(problem: &str) -> Result<T, Error> {
    Err(Error::Invalid(json!({ "file": problem })))
}

/// 由開頭的位元組決定格式；檔名和瀏覽器說的種類都不算。
fn sniff(head: &[u8]) -> Option<&'static str> {
    // QuickTime（.mov）的結構相同，只是品牌是「qt  」。
    if head.len() >= 12 && &head[4..8] == b"ftyp" {
        return (&head[8..12] != b"qt  ").then_some("mp4");
    }
    let has = |part: &[u8]| head.windows(part.len()).any(|found| found == part);
    // 其他 Matroska 檔案寫的是 matroska。
    (head.starts_with(b"\x1a\x45\xdf\xa3") && has(b"\x42\x82") && has(b"webm")).then_some("webm")
}

fn path_of(root: &Path, document: Uuid, video: Uuid, format: &str) -> PathBuf {
    root.join(format!("videos/{document}/{video}.{format}"))
}

fn sha256(path: &Path) -> io::Result<String> {
    let (mut file, mut hash, mut part) = (File::open(path)?, Sha256::new(), vec![0; 1024 * 1024]);
    loop {
        match file.read(&mut part)? {
            0 => return Ok(django::hex(&hash.finalize())),
            count => hash.update(&part[..count]),
        }
    }
}

pub async fn upload(State(app): State<App>, visit: Visit, Id(document): Id, request: Request) -> Answer {
    let user = visit.member()?;
    app.limits.videos.check(&user.id.to_string()).map_err(Error::Throttled)?;
    documents::require_editor(&user)?;
    let site = Site::current(&app.pool).await?;
    let most = site.video_mb() as u64 * 1024 * 1024;
    let Some(upload) = Input::read_up_to(&app, request, most).await?.file else { return refuse("請選擇影片。") };
    documents::require(&app.pool, VISIBLE, document).await?;
    let format: String =
        sqlx::query_scalar("SELECT format FROM documents_document WHERE id = $1").bind(document).fetch_one(&app.pool).await?;
    if format != "md" {
        return refuse("只有 Markdown 文件可以插入影片。");
    }
    if upload.size == 0 {
        return refuse("檔案不得為空。");
    }
    if upload.size > most {
        let mb = site.video_mb();
        let most = if mb >= 1024 && mb % 1024 == 0 { format!("{} GB", mb / 1024) } else { format!("{mb} MB") };
        return refuse(&format!("影片超過上限 {most}。"));
    }
    let mut head = Vec::new();
    File::open(upload.file.path())?.take(64).read_to_end(&mut head)?;
    let Some(format) = sniff(&head) else { return refuse(UNSUPPORTED) };
    let size = upload.size as i64;
    quota::check_space(&app, &site, size).await?;

    let root = app.config.documents.clone();
    let (file, sha256) = files::work(move || {
        let videos = root.join("videos");
        for folder in [&videos, &videos.join(document.to_string())] {
            files::folder(folder)?;
            fs::set_permissions(folder, Permissions::from_mode(0o750))?;
        }
        let file = upload.file;
        fs::set_permissions(file.path(), Permissions::from_mode(0o640))?;
        file.as_file().sync_all()?;
        let sha256 = sha256(file.path())?;
        Ok((file, sha256))
    })
    .await?;

    let mut db = app.pool.begin().await?;
    versions::share_files(&mut db).await?;
    type Stored = (Uuid, String, i64);
    // 再上傳一次會重新計算保留的時間。
    let again: Option<Stored> = sqlx::query_as(
        "UPDATE documents_documentvideo SET uploaded_at = clock_timestamp() WHERE document_id = $1 AND sha256 = $2 RETURNING id, format, size",
    )
    .bind(document)
    .bind(&sha256)
    .fetch_optional(&mut *db)
    .await?;
    let (stored, is_new) = match again {
        Some(stored) => (stored, false),
        None => {
            // 先有檔案才有資料，資料就不會指到不存在的檔案。
            let id = Uuid::new_v4();
            let path = path_of(&app.config.documents, document, id, format);
            let target = path.clone();
            files::work(move || {
                file.persist(&target).map_err(io::Error::from)?;
                Ok(target.parent().map_or(Ok(()), files::sync)?)
            })
            .await?;
            let added: Option<Stored> = sqlx::query_as(
                "INSERT INTO documents_documentvideo (id, document_id, sha256, format, size, created_by_id, created_at, uploaded_at)
                 VALUES ($1, $2, $3, $4, $5, $6, clock_timestamp(), clock_timestamp())
                 ON CONFLICT (document_id, sha256) DO NOTHING RETURNING id, format, size",
            )
            .bind(id)
            .bind(document)
            .bind(&sha256)
            .bind(format)
            .bind(size)
            .bind(user.id)
            .fetch_optional(&mut *db)
            .await?;
            match added {
                Some(stored) => (stored, true),
                None => {
                    // 同時有人上傳了同一部。
                    files::remove(vec![path]);
                    let sql = "SELECT id, format, size FROM documents_documentvideo WHERE document_id = $1 AND sha256 = $2";
                    (sqlx::query_as(sql).bind(document).bind(&sha256).fetch_one(&mut *db).await?, false)
                }
            }
        }
    };
    db.commit().await?;
    images::collect_occasionally(&app).await;
    let (id, format, size) = stored;
    images::uploaded(json!({ "id": id, "url": format!("/api/videos/{id}/"), "format": format, "size": size }), is_new)
}

pub async fn show(State(app): State<App>, visit: Visit, Id(id): Id) -> Answer {
    let found: Option<(Uuid, String, bool)> = sqlx::query_as(
        "SELECT v.document_id, v.format,
            EXISTS (SELECT 1 FROM documents_articlepublication p JOIN documents_versionvideo u ON u.version_id = p.version_id
                    WHERE p.document_id = d.id AND u.video_id = v.id)
         FROM documents_documentvideo v JOIN documents_document d ON d.id = v.document_id WHERE v.id = $1 AND NOT d.is_trashed",
    )
    .bind(id)
    .fetch_optional(&app.pool)
    .await?;
    // 不存在和不能看的回應相同。
    let (document, format, _) = found.filter(|(_, _, is_public)| *is_public || visit.user().is_some()).ok_or(Error::NoPage)?;
    if !path_of(&app.config.documents, document, id, &format).is_file() {
        return Err(Error::NoPage);
    }
    let mut response = web::empty(StatusCode::OK);
    brief_cache(&mut response);
    let ascii = |text: String| HeaderValue::from_str(&text).expect("只有 ASCII");
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, ascii(format!("video/{format}")));
    headers.insert("x-accel-redirect", ascii(format!("/_protected/videos/{document}/{id}.{format}")));
    headers.insert(header::CONTENT_DISPOSITION, ascii(format!("inline; filename=\"video.{format}\"")));
    Ok(response)
}

/// 沒有版本使用，而且在 `$1` 之前上傳的影片 `v`。
pub const UNUSED: &str = " v.uploaded_at < $1 AND NOT EXISTS (SELECT 1 FROM documents_versionvideo u WHERE u.video_id = v.id) ";

/// 可以清掉的數量和大小，不會真的清。
pub async fn unused(app: &App) -> sqlx::Result<(usize, i64)> {
    let sql = format!("SELECT count(*), coalesce(sum(v.size), 0)::bigint FROM documents_documentvideo v WHERE {UNUSED}");
    let (count, size): (i64, i64) =
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(chrono::Utc::now() - grace()).fetch_one(&app.pool).await?;
    Ok((count as usize, size))
}

/// videos/ 要讓 Nginx 讀得到，所以和其他資料夾的權限不同。
pub fn open_folder(root: &Path) -> io::Result<()> {
    fs::set_permissions(root.join("videos"), Permissions::from_mode(0o750))
}

/// 清掉沒有使用、超過保留時間的影片，回傳數量和大小；以及當機時留下、只收到一半的檔案。
pub async fn collect(app: &App) -> sqlx::Result<(usize, i64)> {
    let root = app.config.documents.clone();
    let _ = tokio::task::spawn_blocking(move || remove_abandoned(&root)).await;
    let mut db = app.pool.begin().await?;
    versions::lock_files(&mut db).await?;
    let sql = format!("DELETE FROM documents_documentvideo v WHERE {UNUSED} RETURNING v.id, v.document_id, v.format, v.size");
    let unused: Vec<(Uuid, Uuid, String, i64)> =
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(chrono::Utc::now() - grace()).fetch_all(&mut *db).await?;
    db.commit().await?;
    if !unused.is_empty() {
        files::remove(unused.iter().map(|(id, document, format, _)| path_of(&app.config.documents, *document, *id, format)).collect());
        println!("已清掉 {} 部沒有使用的影片", unused.len());
    }
    Ok((unused.len(), unused.iter().map(|one| one.3).sum()))
}

/// 正常的上傳會馬上改名或刪除，所以超過保留時間的一定是當機留下的。
/// Django 版放在每份文件的資料夾（.upload-*），這裡放在 staging/。
fn remove_abandoned(root: &Path) {
    let list = |folder: PathBuf| fs::read_dir(folder).into_iter().flatten().flatten().map(|entry| entry.path());
    let partial = list(root.join("videos"))
        .flat_map(list)
        .filter(|path| path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.starts_with(".upload-")));
    let limit = Duration::from_secs(grace().num_seconds() as u64);
    for path in partial.chain(list(root.join("staging"))) {
        let is_old = |meta: fs::Metadata| {
            meta.is_file() && meta.modified().is_ok_and(|at| SystemTime::now().duration_since(at).is_ok_and(|age| age > limit))
        };
        if fs::symlink_metadata(&path).is_ok_and(is_old)
            && let Err(error) = fs::remove_file(&path)
        {
            eprintln!("無法刪除只收到一半的檔案：{error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_bytes_decide() {
        assert_eq!(sniff(b"\0\0\0\x20ftypisom\0\0\x02\0"), Some("mp4"));
        assert_eq!(sniff(b"\0\0\0\x14ftypqt  \0\0\0\0"), None);
        assert_eq!(sniff(b"\x1a\x45\xdf\xa3\x9f\x42\x82\x84webm"), Some("webm"));
        assert_eq!(sniff(b"\x1a\x45\xdf\xa3\x9f\x42\x82\x88matroska"), None);
        assert_eq!(sniff(b"ftyp"), None);
    }

    #[test]
    fn only_old_partial_uploads_are_removed() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("videos/one");
        fs::create_dir_all(&folder).unwrap();
        fs::create_dir(root.path().join("staging")).unwrap();
        let old = SystemTime::now() - Duration::from_secs(25 * 3600);
        for (name, at) in [("videos/one/.upload-a", old), ("videos/one/b.mp4", old), ("staging/c", old), ("staging/d", SystemTime::now())] {
            File::create(root.path().join(name)).unwrap().set_modified(at).unwrap();
        }
        remove_abandoned(root.path());
        let left = |name: &str| root.path().join(name).exists();
        assert_eq!(
            [left("videos/one/.upload-a"), left("videos/one/b.mp4"), left("staging/c"), left("staging/d")],
            [false, true, false, true]
        );
    }
}
