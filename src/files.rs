//! 文件的檔案：先放在 staging/，確定要用時再連結到 versions/，任何時候都不會有寫到一半的檔案。

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

use axum::{body::Body, http::header, response::Response};
use serde_json::json;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use tokio_util::io::ReaderStream;
use uuid::Uuid;

use crate::{App, django, markup, text, web::Error};

/// 任何一種文件都不能比這個大。
pub const LARGEST: u64 = 100 * 1024 * 1024;

/// 收到的檔案，內容已經在 staging/。
pub struct Upload {
    pub name: String,
    pub size: u64,
    pub file: NamedTempFile,
}

impl Upload {
    /// 不是從網頁送來的檔案。
    pub async fn of(app: &App, name: String, content: Vec<u8>) -> Result<Upload, Error> {
        let root = app.config.documents.clone();
        work(move || {
            let mut file = temporary(&root)?;
            file.write_all(&content)?;
            Ok(Upload { name, size: content.len() as u64, file })
        })
        .await
    }
}

/// 檢查過、準備存成版本的內容。
pub struct Staged {
    pub file: NamedTempFile,
    pub sha256: String,
    pub size: i64,
    pub text: String,
    pub search_text: String,
}

/// 檔名和副檔名（包含點）。點在開頭或結尾時沒有副檔名。
pub fn split_name(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(at) if at > 0 && at + 1 < name.len() => name.split_at(at),
        _ => (name, ""),
    }
}

/// 可以搜尋的文字。
pub fn searchable(text: &str, format: &str) -> String {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if format == "html" { text::normalize(&markup::visible_text(text)) } else { text::normalize(text) }
}

pub fn folder(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(path)
}

pub fn temporary(root: &Path) -> io::Result<NamedTempFile> {
    let staging = root.join("staging");
    folder(&staging)?;
    NamedTempFile::new_in(staging)
}

pub fn sync(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

/// 在另一個執行緒做會花時間的事，不擋住其他請求。
pub async fn work<T: Send + 'static>(job: impl FnOnce() -> Result<T, Error> + Send + 'static) -> Result<T, Error> {
    tokio::task::spawn_blocking(job).await.unwrap_or(Err(Error::Broken("處理檔案時發生錯誤")))
}

impl Staged {
    pub fn from_upload(upload: Upload, format: &str) -> Result<Staged, Error> {
        let refuse = |text: &str| Err(Error::Invalid(json!({ "file": text })));
        let mut content = Vec::with_capacity(upload.size as usize);
        File::open(upload.file.path())?.read_to_end(&mut content)?;
        let sha256 = django::hex(&Sha256::digest(&content));
        let size = content.len() as i64;
        let Ok(text) = String::from_utf8(content) else { return refuse("檔案必須使用 UTF-8 編碼。") };
        if size == 0 {
            return refuse("檔案不得為空。");
        }
        upload.file.as_file().sync_all()?;
        let search_text = searchable(&text, format);
        Ok(Staged { file: upload.file, sha256, size, text, search_text })
    }

    pub fn from_bytes(root: &Path, content: &[u8], format: &str) -> Result<Staged, Error> {
        let mut file = temporary(root)?;
        file.write_all(content)?;
        Staged::from_upload(Upload { name: String::new(), size: content.len() as u64, file }, format)
    }

    /// 成為這份文件的一個版本，回傳資料庫記錄的路徑。
    pub fn publish(&self, root: &Path, document: Uuid, version: Uuid) -> io::Result<String> {
        let versions = root.join("versions");
        let own = versions.join(document.to_string());
        folder(&own)?;
        fs::hard_link(self.file.path(), own.join(version.to_string()))?;
        [own.as_path(), versions.as_path(), root].into_iter().try_for_each(sync)?;
        Ok(version_path(document, version))
    }
}

pub fn version_path(document: Uuid, version: Uuid) -> String {
    format!("versions/{document}/{version}")
}

/// 讀出一個版本；檔案不見時當成沒有這個版本。
pub fn read_version(root: &Path, document: Uuid, version: Uuid, recorded: &str) -> Result<Vec<u8>, Error> {
    let path = version_path(document, version);
    if recorded != path {
        return Err(Error::NoPage);
    }
    match fs::read(root.join(path)) {
        Ok(content) => Ok(content),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err(Error::NoPage),
        Err(error) => Err(error.into()),
    }
}

/// 同上，並確定內容沒有被改過。
pub fn checked_text(root: &Path, document: Uuid, version: Uuid, recorded: &str, sha256: &str) -> Result<String, Error> {
    let content = read_version(root, document, version, recorded)?;
    if django::hex(&Sha256::digest(&content)) != sha256 {
        return Err(Error::Invalid(json!(["版本檔案完整性檢查失敗。"])));
    }
    let text = String::from_utf8(content).unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned());
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).replace('\0', "\u{fffd}"))
}

/// 邊讀邊送出一個檔案；標頭由呼叫的人補上。檔案不見時當成沒有這個網址。
pub async fn send(path: &Path) -> Result<Response, Error> {
    let file = match tokio::fs::File::open(path).await {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(Error::NoPage),
        Err(error) => return Err(error.into()),
    };
    let size = file.metadata().await?.len();
    let mut response = Response::new(Body::from_stream(ReaderStream::with_capacity(file, 64 * 1024)));
    response.headers_mut().insert(header::CONTENT_LENGTH, size.into());
    Ok(response)
}

/// 刪掉沒有人使用的檔案，資料夾空了也一起刪掉。刪不掉只記錄，不影響已經完成的操作。
pub fn remove(paths: Vec<PathBuf>) {
    let mut folders: Vec<PathBuf> = Vec::new();
    for path in paths {
        match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => eprintln!("無法刪除不再使用的檔案：{error}"),
            _ => folders.extend(path.parent().map(Path::to_path_buf)),
        }
    }
    folders.sort_by_key(|folder| std::cmp::Reverse(folder.components().count()));
    folders.dedup();
    for folder in folders {
        // 還有其他檔案時不會被刪掉。
        let _ = sync(&folder).and_then(|()| fs::remove_dir(&folder));
    }
}

/// 永久刪除一份文件的所有檔案；失敗時之後可以再試一次。
pub fn remove_document(root: &Path, document: Uuid) -> io::Result<()> {
    if !root.join("versions").is_dir() {
        return Err(io::Error::other("找不到存放版本的資料夾"));
    }
    for folder in ["versions", "quarantine/versions", "images", "quarantine/images", "videos", "quarantine/videos"] {
        let folder = root.join(folder);
        let own = folder.join(document.to_string());
        if own.exists() {
            fs::remove_dir_all(own)?;
        }
        if folder.exists() {
            sync(&folder)?;
        }
    }
    Ok(())
}
