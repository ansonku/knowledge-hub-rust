//! 磁碟上的備份：建立、列出、檢查和刪除。對應 backups/storage.py 和 fingerprint.py，兩個版本可以互相使用對方的備份。
//!
//! ```text
//! BACKUP_ROOT/full-20261201-153012/
//!     manifest.json
//!     db.sql.gz        pg_dump 的結果
//!     documents/       每個檔案的硬連結；檔案寫好之後不會再改，所以連結就是當時的內容
//!     imported.json    從別處匯入的備份才有
//! ```

use std::{
    collections::{BTreeSet, HashMap},
    ffi::OsStr,
    fs::{self, DirBuilder, File, Permissions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::LazyLock,
};

use chrono::{DateTime, FixedOffset, Local, SecondsFormat, Utc};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{App, backups::KEEP, backups::human, django, quota::LEAST_FREE};

/// 檢查中的上傳檔案和首次設定的設定碼不備份。
const SKIPPED: [&str; 2] = ["staging", "setup-code.txt"];
const MANIFEST: &str = "manifest.json";
const IMPORTED: &str = "imported.json";
pub const DUMP: &str = "db.sql.gz";
/// 不備份內容的資料表：登入狀態和次數限制。舊的備份不可以讓已經停止的登入恢復。
const EMPTIED: [&str; 3] = ["django_session", "hub_security_cache", "allauth_idp_oidc_token"];

/// 全新的資料庫：結構，以及 Django 一開始就建立的資料。
pub const SCHEMA: &str = include_str!("../schema.sql");
pub const INITIAL: &str = include_str!("../initial-data.sql");

/// 這個程式認得的資料庫遷移，格式是「應用程式.名稱」。
pub static MIGRATIONS: LazyLock<BTreeSet<String>> = LazyLock::new(|| {
    let rows = INITIAL.lines().skip_while(|line| !line.starts_with("COPY public.django_migrations ")).skip(1);
    rows.take_while(|line| *line != "\\.")
        .filter_map(|line| {
            let mut cells = line.split('\t').skip(1);
            Some(format!("{}.{}", cells.next()?, cells.next()?))
        })
        .collect()
});

#[derive(Debug)]
pub enum Failure {
    /// 可以直接給要求的人看。
    Told(String),
    /// 沒有預期到的錯誤，細節只寫進記錄。
    Broken(String),
}

impl Failure {
    pub fn text(&self) -> &str {
        match self {
            Failure::Told(text) | Failure::Broken(text) => text,
        }
    }
}

impl From<sqlx::Error> for Failure {
    fn from(error: sqlx::Error) -> Failure {
        Failure::Broken(error.to_string())
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Failure {
        Failure::Broken(error.to_string())
    }
}

pub type Outcome<T> = Result<T, Failure>;

pub fn told<T>(text: impl Into<String>) -> Outcome<T> {
    Err(Failure::Told(text.into()))
}

/// 在另一個執行緒做會花時間的事。
pub async fn blocking<T: Send + 'static>(job: impl FnOnce() -> Outcome<T> + Send + 'static) -> Outcome<T> {
    tokio::task::spawn_blocking(job).await.unwrap_or_else(|error| Err(Failure::Broken(error.to_string())))
}

// ---- 時間、名稱和鎖 --------------------------------------------------------------------------

/// 主機的時間（/etc/localtime）。備份的名稱和自動備份都用它。
pub fn now() -> DateTime<FixedOffset> {
    Local::now().fixed_offset()
}

pub fn now_text() -> String {
    now().to_rfc3339_opts(SecondsFormat::Secs, false)
}

pub fn stamp() -> String {
    now().format("%Y%m%d-%H%M%S").to_string()
}

/// 同一時間只有一個備份、刪除或還原。start.sh 用 flock(1) 拿同一個鎖；檔案關閉時放開。
pub struct Held(#[allow(dead_code)] File);

fn lock_file(app: &App) -> io::Result<File> {
    fs::create_dir_all(&app.config.backups)?;
    File::options().append(true).create(true).open(app.config.backups.join(".lock"))
}

/// 別人拿著鎖時回傳 None。
pub fn try_hold(app: &App) -> Outcome<Option<Held>> {
    let file = lock_file(app)?;
    match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(Some(Held(file))),
        Err(rustix::io::Errno::WOULDBLOCK) => Ok(None),
        Err(error) => Err(io::Error::from(error).into()),
    }
}

/// 等到拿到鎖為止。
pub async fn hold(app: &App) -> Outcome<Held> {
    let app = app.clone();
    blocking(move || {
        let file = lock_file(&app)?;
        rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive).map_err(io::Error::from)?;
        Ok(Held(file))
    })
    .await
}

fn is_name(name: &str) -> bool {
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(full|pre-restore|pre-reset)-[0-9]{8}-[0-9]{6}$").expect("寫法正確"));
    NAME.is_match(name)
}

/// 最後 15 個字是建立的時間。
fn made_at(name: &str) -> &str {
    &name[name.len() - 15..]
}

async fn new_name(app: &App, kind: &str) -> String {
    loop {
        let name = format!("{kind}-{}", stamp());
        let folder = &app.config.backups;
        if !folder.join(&name).exists() && !folder.join(format!("{name}.part")).exists() {
            return name;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}

// ---- 空間 ----------------------------------------------------------------------------------

/// 磁碟的（全部, 剩餘）。
pub fn disk(app: &App) -> io::Result<(i64, i64)> {
    let disk = rustix::fs::statvfs(&app.config.backups)?;
    Ok(((disk.f_blocks * disk.f_frsize) as i64, (disk.f_bavail * disk.f_frsize) as i64))
}

/// （剩餘, 需要）。匯出的資料庫會壓縮，檔案是連結，用資料庫的大小估計很寬鬆。
pub async fn space(app: &App) -> Outcome<(i64, i64)> {
    let size: i64 = sqlx::query_scalar("SELECT pg_database_size(current_database())").fetch_one(&app.pool).await?;
    Ok((disk(app)?.1, LEAST_FREE as i64 + size))
}

// ---- 資料庫工具 ------------------------------------------------------------------------------

/// 從 DATABASE_URL 取出連線的各個部分；密碼用環境變數傳，才不會出現在程式列表裡。
pub struct Server {
    host: String,
    port: Option<String>,
    user: String,
    password: String,
    pub database: String,
}

impl Server {
    pub fn of(app: &App) -> Outcome<Server> {
        Server::parse(&app.config.database_url).ok_or_else(|| Failure::Told("DATABASE_URL 的格式不正確。".into()))
    }

    fn parse(url: &str) -> Option<Server> {
        let plain = |text: &str| percent_encoding::percent_decode_str(text).decode_utf8_lossy().into_owned();
        let rest = url.split_once("://")?.1;
        let (place, database) = rest.split_once('/')?;
        let (person, place) = place.rsplit_once('@').unwrap_or(("", place));
        let (user, password) = person.split_once(':').unwrap_or((person, ""));
        let (host, port) = match place.rsplit_once(':') {
            Some((host, port)) if port.bytes().all(|b| b.is_ascii_digit()) => (host, Some(port.to_string())),
            _ => (place, None),
        };
        let database = plain(database.split('?').next()?);
        let host = if host.is_empty() { "localhost" } else { host.trim_matches(['[', ']']) };
        Some(Server { host: plain(host), port, user: plain(user), password: plain(password), database })
            .filter(|server| !server.database.is_empty())
    }

    pub fn command(&self, program: &str, database: &str) -> Command {
        let mut command = Command::new(program);
        command.args(["-h", &self.host, "-U", &self.user, "-d", database]).env("PGPASSWORD", &self.password);
        if let Some(port) = &self.port {
            command.args(["-p", port]);
        }
        command
    }
}

/// 錯誤訊息的最後一段；沒有訊息時用結束碼。
pub fn ending(error: &[u8], status: std::process::ExitStatus) -> String {
    let text = String::from_utf8_lossy(error).trim().to_string();
    if text.is_empty() {
        return status.code().unwrap_or(-1).to_string();
    }
    let skip = text.chars().count().saturating_sub(300);
    text.chars().skip(skip).collect()
}

fn dump_database(app: &App, target: &Path) -> Outcome<()> {
    let server = Server::of(app)?;
    let mut command = server.command("pg_dump", &server.database);
    command.arg("--no-owner").args(EMPTIED.map(|table| format!("--exclude-table-data=public.{table}")));
    let mut out = GzEncoder::new(File::create(target)?, Compression::best());
    let mut process = match command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return told("找不到 pg_dump，請更新到包含備份功能的映像檔。"),
        process => process?,
    };
    let copied = process.stdout.take().map_or(Ok(0), |mut dump| io::copy(&mut dump, &mut out));
    let done = process.wait_with_output()?;
    if !done.status.success() {
        return told(format!("匯出資料庫失敗：{}", ending(&done.stderr, done.status)));
    }
    copied?;
    out.finish()?.sync_all()?;
    Ok(())
}

// ---- 檔案 ----------------------------------------------------------------------------------

#[derive(Default)]
pub struct Copied {
    pub files: usize,
    pub bytes: u64,
    /// 不在同一個掛載點時不能用連結，改成複製。
    pub is_copy: bool,
}

/// 連結，不能連結就複製（連同修改時間）。
pub fn place(from: &Path, to: &Path, is_copy: &mut bool) -> io::Result<()> {
    if !*is_copy {
        match fs::hard_link(from, to) {
            Err(error) if error.kind() == io::ErrorKind::CrossesDevices => *is_copy = true,
            done => return done,
        }
    }
    fs::copy(from, to)?;
    let modified = fs::metadata(from)?.modified()?;
    File::options().write(true).open(to)?.set_modified(modified)
}

/// 用連結在 `to` 重建整個資料夾。
pub fn snapshot(from: &Path, to: &Path) -> io::Result<Copied> {
    let mut copied = Copied::default();
    copy_folder(from, to, true, &mut copied)?;
    Ok(copied)
}

fn copy_folder(from: &Path, to: &Path, is_top: bool, copied: &mut Copied) -> io::Result<()> {
    fs::create_dir(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        if is_top && SKIPPED.iter().any(|name| entry.file_name() == OsStr::new(name)) {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_folder(&entry.path(), &to.join(entry.file_name()), false, copied)?;
        } else if kind.is_file() {
            place(&entry.path(), &to.join(entry.file_name()), &mut copied.is_copy)?;
            copied.files += 1;
            copied.bytes += entry.metadata()?.len();
        }
    }
    // 最後才改，因為權限可能會變成不能寫入。
    fs::set_permissions(to, Permissions::from_mode(fs::metadata(from)?.mode() & 0o7777))
}

pub fn sha256(path: &Path) -> io::Result<String> {
    let mut digest = Sha256::new();
    let mut file = File::open(path)?;
    let mut block = vec![0; 1 << 20];
    loop {
        match file.read(&mut block)? {
            0 => return Ok(django::hex(&digest.finalize())),
            size => digest.update(&block[..size]),
        }
    }
}

/// 資料夾底下的所有檔案；資料夾不存在時是空的。
fn files_under(folder: &Path) -> Vec<PathBuf> {
    let (mut found, mut folders) = (Vec::new(), vec![folder.to_path_buf()]);
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) { folders.push(entry.path()) } else { found.push(entry.path()) }
        }
    }
    found
}

// ---- 有沒有變動 ------------------------------------------------------------------------------

/// 沒有人改網站也會變的資料表。新的資料表在列入之前都算變動：多做一次備份沒有壞處。
const IGNORED_TABLES: [&str; 19] = [
    "django_session",
    "hub_security_cache",
    "allauth_idp_oidc_token",
    "users_auditlog",
    "documents_previewticket",
    "messaging_linkcode",
    "documents_documentview",
    "documents_articleviewdaily",
    "backups_backupjob",
    "backups_backuprecord",
    "backups_backupstate",
    "backups_backupschedule",
    "messaging_outbox",
    "messaging_messengerstate",
    "messaging_alertstate",
    "messaging_pendingphoto",
    "faces_faceservicestate",
    "faces_facejob",
    "comments_blockedcount",
];

fn ignored_columns(table: &str) -> &'static [&'static str] {
    match table {
        "users_user" => &["last_login"],
        "mfa_authenticator" => &["last_used_at"],
        "comments_visitor" => &["last_seen_at"],
        "linkbooks_linkconnection" => &["last_used_at"],
        "messaging_telegramlink" => &["awaiting", "awaiting_until", "uploads_day", "uploads_count"],
        _ => &[],
    }
}

/// 所有資料表和檔案（路徑和大小）的雜湊值；和備份裡的相同，就代表網站沒有變動。
pub async fn fingerprint(app: &App) -> Outcome<String> {
    let mut digest = Sha256::new();
    let mut db = app.pool.acquire().await?;
    let tables: Vec<String> =
        sqlx::query_scalar("SELECT tablename::text FROM pg_tables WHERE schemaname = 'public' ORDER BY pg_tables.tablename")
            .fetch_all(&mut *db)
            .await?;
    for table in tables.iter().filter(|table| !IGNORED_TABLES.contains(&table.as_str())) {
        // 排序過，因為修改一筆資料會改變它在表裡的位置。
        let sql = format!(
            "SELECT count(*), md5(coalesce(string_agg(line, '' ORDER BY line), '')) FROM
                (SELECT md5((to_jsonb(t) - $1::text[])::text) AS line FROM public.\"{}\" t) lines",
            table.replace('"', "\"\"")
        );
        let (count, hash): (i64, String) =
            sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(ignored_columns(table)).fetch_one(&mut *db).await?;
        digest.update(format!("{table} {count} {hash}\n"));
    }
    let root = app.config.documents.clone();
    let lines = blocking(move || {
        let mut lines: Vec<String> = files_under(&root)
            .iter()
            .filter_map(|path| {
                let name = path.strip_prefix(&root).ok()?;
                let is_skipped = name.iter().next().is_some_and(|first| SKIPPED.iter().any(|name| first == OsStr::new(name)));
                // 剛剛才刪掉的檔案讀不到大小，略過。
                let size = fs::symlink_metadata(path).ok().filter(|_| !is_skipped)?.len();
                Some(format!("{} {size}\n", name.display()))
            })
            .collect();
        lines.sort();
        Ok(lines)
    })
    .await?;
    lines.iter().for_each(|line| digest.update(line));
    Ok(django::hex(&digest.finalize()))
}

// ---- 一份備份 --------------------------------------------------------------------------------

/// 誰要求這份備份。
#[derive(Clone, Copy, PartialEq)]
pub enum Source {
    Admin,
    Command,
    PreRestore,
    PreReset,
    Schedule,
}

impl Source {
    pub const ALL: [(Source, &str, &str, &str); 5] = [
        (Source::Admin, "admin", "管理中心", "full"),
        (Source::Command, "command", "指令", "full"),
        (Source::PreRestore, "pre_restore", "還原前自動", "pre-restore"),
        (Source::PreReset, "pre_reset", "重設前自動", "pre-reset"),
        (Source::Schedule, "schedule", "自動", "full"),
    ];

    fn row(self) -> (&'static str, &'static str) {
        let row = Source::ALL.iter().find(|row| row.0 == self).expect("每一種都在表裡");
        (row.1, row.3)
    }

    pub fn name(self) -> &'static str {
        self.row().0
    }

    fn kind(self) -> &'static str {
        self.row().1
    }

    pub fn from_name(name: &str) -> Option<Source> {
        Source::ALL.iter().find(|row| row.1 == name).map(|row| row.0)
    }

    /// 給人看的名稱；不認得就用原本的字。
    pub fn label(name: &str) -> &str {
        Source::ALL.iter().find(|row| row.1 == name).map_or(name, |row| row.2)
    }
}

async fn applied_migrations(app: &App) -> sqlx::Result<BTreeSet<String>> {
    let names: Vec<String> = sqlx::query_scalar("SELECT app || '.' || name FROM django_migrations").fetch_all(&app.pool).await?;
    Ok(names.into_iter().collect())
}

/// 建立一份備份，要先拿到鎖。失敗時不留下任何東西。
///
/// `progress` 收到 `Step::Named` 是在匯出資料庫之前，所以匯出的內容裡已經有這份備份的名稱。`protect` 是這次不可以清掉的備份。
pub async fn create<F, W>(app: &App, source: Source, actor: &str, protect: &str, mut progress: F) -> Outcome<String>
where
    F: FnMut(Step) -> W,
    W: Future<Output = ()>,
{
    let (free, need) = space(app).await?;
    if free < need {
        return told(format!("磁碟剩餘空間不足：剩 {}，備份至少需要 {}。", human(free), human(need)));
    }
    let name = new_name(app, source.kind()).await;
    progress(Step::Named(name.clone())).await;
    let part = app.config.backups.join(format!("{name}.part"));
    DirBuilder::new().mode(0o700).create(&part)?;
    let made = fill(app, source, actor, &name, &part, &mut progress).await;
    if let Err(failure) = made {
        let _ = fs::remove_dir_all(&part);
        return Err(failure);
    }
    prune(app, source.kind(), protect, source == Source::Schedule).await?;
    Ok(name)
}

pub enum Step {
    Named(String),
    At(&'static str),
}

async fn fill<F, W>(app: &App, source: Source, actor: &str, name: &str, part: &Path, progress: &mut F) -> Outcome<()>
where
    F: FnMut(Step) -> W,
    W: Future<Output = ()>,
{
    progress(Step::At("dump")).await;
    let migrations = applied_migrations(app).await?;
    // 在匯出之前算：這段時間的變動下次會被當成有變動。
    let contents = fingerprint(app).await?;
    let (own, target) = (app.clone(), part.join(DUMP));
    blocking(move || dump_database(&own, &target)).await?;
    progress(Step::At("snapshot")).await;
    let (from, to) = (app.config.documents.clone(), part.join("documents"));
    let copied = blocking(move || Ok(snapshot(&from, &to)?)).await?;
    progress(Step::At("finish")).await;
    let dump = part.join(DUMP);
    let (bytes, sha) = blocking(move || Ok((fs::metadata(&dump)?.len(), sha256(&dump)?))).await?;
    let (members, admins, documents): (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM users_user), (SELECT count(*) FROM users_user WHERE role = 'admin' AND is_active),
            (SELECT count(*) FROM documents_document WHERE NOT is_trashed)",
    )
    .fetch_one(&app.pool)
    .await?;
    let manifest = json!({
        "format": 1, "name": name, "kind": source.kind(), "source": source.name(), "actor": actor, "created_at": now_text(),
        "hub_version": app.config.hub_version, "revision": app.config.revision, "migrations": migrations,
        "database": { "file": DUMP, "bytes": bytes, "sha256": sha },
        "documents": { "files": copied.files, "bytes": copied.bytes, "mode": if copied.is_copy { "copy" } else { "link" } },
        "counts": { "members": members, "admins": admins, "documents": documents }, "fingerprint": contents,
    });
    write_json(&part.join(MANIFEST), &manifest)?;
    fs::rename(part, app.config.backups.join(name))?;
    Ok(())
}

fn write_json(path: &Path, value: &Value) -> io::Result<()> {
    let mut file = File::create(path)?;
    writeln!(file, "{value:#}")?;
    file.sync_all()
}

/// 完成的備份的名稱，新的在前面。`kind` 是空字串時不分種類。
pub fn names(app: &App, kind: &str) -> Vec<String> {
    let entries = fs::read_dir(&app.config.backups).into_iter().flatten().flatten();
    let mut found: Vec<String> = entries
        .filter_map(|entry| entry.file_name().into_string().ok().filter(|name| is_name(name) && entry.path().is_dir()))
        .filter(|name| kind.is_empty() || name.strip_prefix(kind).is_some_and(|rest| rest.starts_with('-')))
        .collect();
    found.sort_by(|a, b| made_at(b).cmp(made_at(a)));
    found
}

/// 刪掉超過份數的舊備份。自動的和手動的分開計算，才不會互相擠掉；匯入的不計算也不刪除。
pub async fn prune(app: &App, kind: &str, protect: &str, automatic: bool) -> Outcome<()> {
    let keep = if automatic {
        let keep: Option<i16> =
            sqlx::query_scalar("SELECT keep FROM backups_backupschedule WHERE id = 1").fetch_optional(&app.pool).await?;
        keep.unwrap_or(3).max(1) as usize
    } else {
        KEEP.iter().find(|row| row.0 == kind).map_or(3, |row| row.1)
    };
    let folder = &app.config.backups;
    let kept = names(app, kind).into_iter().filter(|name| {
        let is_automatic = read_manifest(&folder.join(name)).is_some_and(|manifest| manifest["source"] == "schedule");
        name != protect && read_imported(&folder.join(name)).is_none() && is_automatic == automatic
    });
    for name in kept.skip(keep) {
        fs::remove_dir_all(folder.join(name))?;
    }
    Ok(())
}

pub fn path_of(app: &App, name: &str) -> Outcome<PathBuf> {
    if !is_name(name) {
        return told(format!("備份名稱不正確：{name}"));
    }
    let path = app.config.backups.join(name);
    if path.is_dir() { Ok(path) } else { told(format!("找不到備份 {name}。")) }
}

pub fn remove(app: &App, name: &str) -> Outcome<()> {
    Ok(fs::remove_dir_all(path_of(app, name)?)?)
}

/// 做到一半就停止的備份會留下 .part 資料夾。
pub fn remove_unfinished(app: &App) {
    for entry in fs::read_dir(&app.config.backups).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().ends_with(".part") {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

pub fn read_manifest(path: &Path) -> Option<Value> {
    let manifest: Value = serde_json::from_slice(&fs::read(path.join(MANIFEST)).ok()?).ok()?;
    Some(manifest).filter(|manifest| manifest["format"] == 1)
}

/// 匯入的時間和檔名。
pub fn read_imported(path: &Path) -> Option<(DateTime<Utc>, String)> {
    let imported: Value = serde_json::from_slice(&fs::read(path.join(IMPORTED)).ok()?).ok()?;
    let at = DateTime::parse_from_rfc3339(imported["imported_at"].as_str()?).ok()?;
    Some((at.to_utc(), imported["file"].as_str().unwrap_or("").chars().take(255).collect()))
}

/// 記下這份備份是匯入的，之後不會自動刪除。
pub fn mark_imported(app: &App, name: &str, file: &str) -> Outcome<()> {
    let path = path_of(app, name)?;
    if read_manifest(&path).is_none() {
        return told(format!("{name} 的 manifest.json 不存在或無法讀取。"));
    }
    let temporary = path.join(format!("{IMPORTED}.part"));
    write_json(&temporary, &json!({ "imported_at": now_text(), "file": file.rsplit('/').next().unwrap_or("") }))?;
    Ok(fs::rename(temporary, path.join(IMPORTED))?)
}

/// 每份備份的（manifest, 刪除可釋出的空間），以及全部占用的空間。
///
/// 只有這份備份用到的檔案（連結數 1）刪除後才會釋出。占用的空間只算網站已經沒有的檔案，每個算一次。
fn scan(app: &App) -> io::Result<(Vec<(Value, u64)>, u64)> {
    let (mut found, mut used) = (Vec::new(), 0);
    let mut seen: HashMap<(u64, u64), (u64, u64, u64)> = HashMap::new();
    for name in names(app, "") {
        let path = app.config.backups.join(&name);
        let Some(mut manifest) = read_manifest(&path) else { continue };
        // 以資料夾的名稱為準；複製出來的資料夾，裡面寫的可能是別的名稱。
        manifest["name"] = json!(name);
        let own: u64 = [MANIFEST, DUMP].iter().filter_map(|item| fs::metadata(path.join(item)).ok()).map(|file| file.len()).sum();
        used += own;
        let mut frees = own;
        for file in files_under(&path.join("documents")) {
            let info = fs::symlink_metadata(file)?;
            let entry = seen.entry((info.dev(), info.ino())).or_default();
            *entry = (entry.0 + 1, info.nlink(), info.len());
            if info.nlink() == 1 {
                frees += info.len();
            }
        }
        found.push((manifest, frees));
    }
    used += seen.values().filter(|(times, links, _)| times >= links).map(|(_, _, size)| size).sum::<u64>();
    Ok((found, used))
}

/// 把磁碟上的備份抄到資料庫，給管理中心看。
pub async fn refresh(app: &App) -> Outcome<()> {
    let own = app.clone();
    let (found, used) = blocking(move || Ok(scan(&own)?)).await?;
    let disk = disk(app).ok();
    let mut db = app.pool.begin().await?;
    // 服務和指令可能同時在做，一次一個。
    crate::backups::lock_state(&mut db).await?;
    sqlx::query("DELETE FROM backups_backuprecord").execute(&mut *db).await?;
    for (manifest, frees) in found {
        let text = |name: &str| manifest[name].as_str().unwrap_or("").to_string();
        let count = |name: &str| manifest["counts"][name].as_i64().map(|count| count as i32);
        let Ok(created) = DateTime::parse_from_rfc3339(&text("created_at")) else {
            eprintln!("備份 {} 的 manifest.json 沒有建立時間，略過", text("name"));
            continue;
        };
        let imported = read_imported(&app.config.backups.join(text("name")));
        sqlx::query(
            "INSERT INTO backups_backuprecord (name, kind, source, actor, created_at, hub_version, revision, db_bytes, file_count, file_bytes,
                frees_bytes, mode, members, admins, documents, imported_at, imported_from)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17)",
        )
        .bind(text("name"))
        .bind(text("kind"))
        .bind(text("source"))
        .bind(text("actor"))
        .bind(created)
        .bind(text("hub_version"))
        .bind(text("revision"))
        .bind(manifest["database"]["bytes"].as_i64().unwrap_or(0))
        .bind(manifest["documents"]["files"].as_i64().unwrap_or(0) as i32)
        .bind(manifest["documents"]["bytes"].as_i64().unwrap_or(0))
        .bind(frees as i64)
        .bind(manifest["documents"]["mode"].as_str().unwrap_or(""))
        .bind(count("members"))
        .bind(count("admins"))
        .bind(count("documents"))
        .bind(imported.as_ref().map(|imported| imported.0))
        .bind(imported.map_or(String::new(), |imported| imported.1))
        .execute(&mut *db)
        .await?;
    }
    sqlx::query(
        "UPDATE backups_backupstate SET scanned_at = now(), used_bytes = $1, disk_total_bytes = $2, disk_free_bytes = $3 WHERE id = 1",
    )
    .bind(used as i64)
    .bind(disk.map(|disk| disk.0))
    .bind(disk.map(|disk| disk.1))
    .execute(&mut *db)
    .await?;
    Ok(db.commit().await?)
}

/// 一份備份能不能用。
#[derive(Default)]
pub struct Checked {
    pub problems: Vec<String>,
    /// 備份有、這個程式沒有的遷移：備份比較新。
    pub newer: Vec<String>,
    /// 這個程式有、備份沒有的遷移：備份比較舊。Rust 版不會更新資料庫結構，所以不能還原。
    pub older: Vec<String>,
}

pub async fn check(app: &App, name: &str) -> Outcome<Checked> {
    let path = path_of(app, name)?;
    blocking(move || {
        let mut checked = Checked::default();
        let Some(manifest) = read_manifest(&path) else {
            checked.problems.push("manifest.json 不存在或無法讀取。".into());
            return Ok(checked);
        };
        let dump = path.join(DUMP);
        if dump.is_file() {
            if manifest["database"]["sha256"] != sha256(&dump)? {
                checked.problems.push("db.sql.gz 的 SHA-256 和 manifest 不符。".into());
            }
            if io::copy(&mut GzDecoder::new(File::open(&dump)?), &mut io::sink()).is_err() {
                checked.problems.push("db.sql.gz 不是完整的 gzip 檔。".into());
            }
        } else {
            checked.problems.push("缺少 db.sql.gz。".into());
        }
        let (count, recorded) = (files_under(&path.join("documents")).len(), &manifest["documents"]["files"]);
        if *recorded != count {
            checked.problems.push(format!("documents/ 有 {count} 個檔案，manifest 記錄的是 {recorded} 個。"));
        }
        let held = manifest["migrations"].as_array().into_iter().flatten().filter_map(|name| name.as_str().map(str::to_string));
        let held: BTreeSet<String> = held.collect();
        checked.newer = held.difference(&MIGRATIONS).cloned().collect();
        checked.older = MIGRATIONS.difference(&held).cloned().collect();
        Ok(checked)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_strict() {
        assert!(is_name("full-20261201-153012") && is_name("pre-restore-20261201-153012"));
        assert!(!is_name("../full-20261201-153012") && !is_name("full-20261201-153012.part") && !is_name("full-20261201-153012\n"));
    }

    #[test]
    fn database_address_is_taken_apart() {
        let server = Server::parse("postgres://hub:p%40ss:w@db.local:15433/km?sslmode=disable").unwrap();
        assert_eq!((server.host.as_str(), server.port.as_deref(), server.user.as_str()), ("db.local", Some("15433"), "hub"));
        assert_eq!((server.password.as_str(), server.database.as_str()), ("p@ss:w", "km"));
        assert_eq!(Server::parse("postgres://hub@db/km").unwrap().port, None);
        assert!(Server::parse("postgres://hub@db/").is_none());
    }

    #[test]
    fn the_program_knows_its_migrations() {
        assert!(MIGRATIONS.len() > 50 && MIGRATIONS.contains("backups.0001_initial"));
    }
}
