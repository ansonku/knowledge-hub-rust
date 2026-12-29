//! 首次設定：還沒有管理員時，啟動後開放一小時；超過時限要輸入主機上的設定碼。

use std::{
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    sync::{Mutex, PoisonError},
    time::SystemTime,
};

use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use sqlx::{FromRow, PgConnection};

use crate::{
    App, accounts, django,
    input::{Body, Fields, Text},
    mfa::CODE_LETTERS,
    passwords,
    site::Site,
    users::{Role, User, audit, is_username},
    visit::Visit,
    web::{self, Answer, Error, redirect},
};

const PERMIT: &str = "setup_permit_until";
const PERMIT_MINUTES: i64 = 30;
const MOST_ATTEMPTS: u32 = 5;
const TOO_MANY: &str = "設定碼輸入錯誤太多次，請 10 分鐘後再試。";
const TERMS_VERSION: i64 = 1;

#[derive(FromRow)]
struct Progress {
    opened_at: Option<DateTime<Utc>>,
    code_hash: String,
    completed_at: Option<DateTime<Utc>>,
}

impl Progress {
    fn left(&self) -> Duration {
        self.opened_at.map_or(Duration::zero(), |at| (at + Duration::hours(1) - Utc::now()).max(Duration::zero()))
    }
}

/// 已經確定設定完成。還原或重設會換掉資料庫，所以要看備份服務的檔案有沒有變。
#[derive(Default)]
pub struct Settled(Mutex<Option<Option<SystemTime>>>);

fn operation_mark(app: &App) -> Option<SystemTime> {
    std::fs::metadata(app.config.state.join("last-operation.json")).and_then(|file| file.modified()).ok()
}

fn remember(app: &App) {
    *app.settled.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(operation_mark(app));
}

/// 是不是還在等待首次設定。
pub async fn pending(app: &App) -> bool {
    if *app.settled.0.lock().unwrap_or_else(PoisonError::into_inner) == Some(operation_mark(app)) {
        return false;
    }
    match load(app).await {
        Ok(Some(Progress { completed_at: None, .. })) => true,
        Ok(_) => {
            remember(app);
            false
        }
        Err(_) => false,
    }
}

async fn load(app: &App) -> sqlx::Result<Option<Progress>> {
    sqlx::query_as("SELECT opened_at, code_hash, completed_at FROM users_setupstate WHERE id = 1").fetch_optional(&app.pool).await
}

/// 等待設定時，網頁轉到 /setup/，API 回 503。
pub async fn block(app: &App, path: &str) -> Option<Response> {
    const OPEN: [&str; 7] = ["/api/health", "/api/setup/", "/setup/", "/assets/", "/favicon", "/api/maintenance", "/maintenance/"];
    if OPEN.iter().any(|open| path.starts_with(open)) || !pending(app).await {
        return None;
    }
    if path.starts_with("/api/") {
        let body = json!({ "detail": "系統尚未完成首次設定。", "setup_required": true });
        return Some((StatusCode::SERVICE_UNAVAILABLE, Json(body)).into_response());
    }
    Some(redirect("/setup/"))
}

// ---- 開放與關閉 ------------------------------------------------------------------------------

async fn has_admin(db: &mut PgConnection) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users_user WHERE role = 'admin' AND is_active)").fetch_one(db).await
}

fn code_file(app: &App) -> PathBuf {
    app.config.documents.join("setup-code.txt")
}

/// 先寫到暫存檔再換過去，任何時候都不會讀到一半的內容。
fn write_code(app: &App, code: &str) -> std::io::Result<()> {
    let target = code_file(app);
    std::fs::create_dir_all(&app.config.documents)?;
    let temporary = app.config.documents.join(format!(".setup-code-{}", django::random_key(8)));
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temporary)?;
    let parts: Vec<&str> = (0..code.len()).step_by(4).map(|at| &code[at..at + 4]).collect();
    let done = writeln!(file, "{}", parts.join("-")).and_then(|()| file.sync_all()).and_then(|()| std::fs::rename(&temporary, target));
    if done.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    done
}

/// 啟動時執行：沒有管理員就開放首次設定，有的話就關閉。
pub async fn prepare(app: &App) -> Result<(), Box<dyn std::error::Error>> {
    let mut db = app.pool.acquire().await?;
    if has_admin(&mut db).await? {
        close(app, &mut db).await?;
        return Ok(());
    }
    let code = django::random_text(12, CODE_LETTERS);
    write_code(app, &code)?;
    let hash = django::hash_password(&code).await;
    sqlx::query(
        "INSERT INTO users_setupstate (id, opened_at, code_hash, completed_at) VALUES (1, now(), $1, NULL)
         ON CONFLICT (id) DO UPDATE SET opened_at = now(), code_hash = $1, completed_at = NULL",
    )
    .bind(hash)
    .execute(&mut *db)
    .await?;
    // 只寫出檔案的位置，不寫出設定碼。
    println!("首次設定已開放一小時：請在瀏覽器開啟網站完成設定。超過時限時需要設定碼，存放在 {}", code_file(app).display());
    Ok(())
}

async fn close(app: &App, db: &mut PgConnection) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO users_setupstate (id, code_hash, completed_at) VALUES (1, '', now())
         ON CONFLICT (id) DO UPDATE SET code_hash = '', completed_at = now()",
    )
    .execute(db)
    .await?;
    let _ = std::fs::remove_file(code_file(app));
    Ok(())
}

// ---- 關於 ----------------------------------------------------------------------------------

/// 版本、開發者和條款。
pub fn about() -> Value {
    let mut terms: Vec<(String, Vec<&str>)> = Vec::new();
    for line in include_str!("../assets/terms.md").lines() {
        if let Some(title) = line.strip_prefix("## ") {
            terms.push((title.trim().into(), Vec::new()));
        } else if let Some((_, body)) = terms.last_mut().filter(|_| !line.trim().is_empty()) {
            body.push(line.trim());
        }
    }
    let terms: Vec<Value> = terms.into_iter().map(|(title, body)| json!({ "title": title, "body": body.join("\n") })).collect();
    json!({
        "version": "1.0.0",
        "developer": { "name": "ansonku", "email": "ansonku@gmail.com", "github": "https://github.com/ansonku/knowledge-hub" },
        "copyright": "2026 ansonku", "license": "", "support": { "github_sponsors": "", "buy_me_a_coffee": "" },
        "terms_version": TERMS_VERSION, "terms": terms,
    })
}

// ---- API -----------------------------------------------------------------------------------

fn permitted(visit: &Visit) -> bool {
    visit.get(PERMIT).and_then(|until| until.as_f64()).is_some_and(|until| accounts::unix_time() < until)
}

fn grant(visit: &Visit) {
    visit.put(PERMIT, json!(accounts::unix_time() + (PERMIT_MINUTES * 60) as f64));
}

fn checks(app: &App) -> Value {
    let (config, folder) = (&app.config, &app.config.documents);
    let disk = rustix::fs::statvfs(folder)
        .ok()
        .map(|disk| json!({ "total_bytes": disk.f_blocks * disk.f_frsize, "free_bytes": disk.f_bavail * disk.f_frsize }));
    let writable = folder.is_dir() && rustix::fs::access(folder, rustix::fs::Access::WRITE_OK).is_ok();
    json!({
        "https": config.is_https(), "origin": config.public_origin, "database": true, "storage_writable": writable, "disk": disk,
        "smtp": config.smtp.is_some(), "google_login": false, "mfa_key": config.has_mfa_key,
    })
}

async fn restore_status(app: &App, visit: &Visit) -> sqlx::Result<Value> {
    let (backups, online): (i64, bool) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM backups_backuprecord),
                EXISTS (SELECT 1 FROM backups_backupstate WHERE id = 1 AND worker_seen_at > now() - interval '2 minutes')",
    )
    .fetch_one(&app.pool)
    .await?;
    let last: Value = std::fs::read(app.config.state.join("last-operation.json"))
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default();
    let reset = last["operation"] == "reset" && last["status"] == "done";
    let until = visit.get("setup_restore_permit_until").and_then(|until| until.as_f64());
    Ok(json!({
        "backups": backups, "worker_online": online, "permitted": until.is_some_and(|until| accounts::unix_time() < until), "pass": false,
        "reset_at": if reset { last["finished_at"].clone() } else { Value::Null },
    }))
}

pub async fn status(State(app): State<App>, visit: Visit) -> Answer {
    let state = if pending(&app).await { load(&app).await? } else { None };
    let Some(state) = state else { return web::ok(json!({ "required": false })) };
    let left = state.left();
    web::ok(json!({
        "restore": restore_status(&app, &visit).await?, "required": true, "window_seconds": left.num_seconds(),
        "code_required": left.is_zero() && !permitted(&visit), "permitted": permitted(&visit), "code_file": code_file(&app).to_string_lossy(),
        "about": about(), "checks": checks(&app),
    }))
}

fn gone() -> Response {
    (StatusCode::GONE, Json(json!({ "detail": "首次設定已經完成。" }))).into_response()
}

/// 開始設定：一小時內不用設定碼，之後要。通過後有 30 分鐘可以完成。
pub async fn verify(State(app): State<App>, visit: Visit, Body(data): Body) -> Answer {
    let state = if pending(&app).await { load(&app).await? } else { None };
    let Some(state) = state else { return Ok(gone()) };
    let mut fields = Fields::of(&data);
    let code = fields.text("code", Text { most: 40, ..Text::optional() });
    fields.done()?;
    if state.left().is_zero() {
        let attempts = &app.limits.setup_code;
        if attempts.get(&visit.address) >= MOST_ATTEMPTS {
            return Err(Error::TooMany(TOO_MANY, 600));
        }
        let code: String = code.unwrap_or_default().to_uppercase().chars().filter(|c| c.is_alphanumeric()).collect();
        if code.is_empty() || !django::check_password(&code, &state.code_hash).await {
            let left = MOST_ATTEMPTS.saturating_sub(attempts.add(&visit.address));
            eprintln!("設定碼不正確（這個來源還可以再試 {left} 次）");
            let text = if left == 0 { TOO_MANY.to_string() } else { format!("設定碼不正確，還可以再試 {left} 次。") };
            return Err(Error::Invalid(json!({ "code": text })));
        }
        attempts.clear(&visit.address);
    }
    grant(&visit);
    web::ok(json!({ "permitted": true }))
}

pub async fn complete(State(app): State<App>, visit: Visit, Body(data): Body) -> Answer {
    if !pending(&app).await {
        return Ok(gone());
    }
    if !permitted(&visit) {
        let body = json!({ "detail": "設定許可已過期，請重新開始設定。", "permit_expired": true });
        return Ok((StatusCode::FORBIDDEN, Json(body)).into_response());
    }
    let mut fields = Fields::of(&data);
    let version = fields.number("terms_version", None, false);
    let mut admin = None;
    if let Some(group) = fields.group("admin", true) {
        let mut inner = Fields::of(group);
        let name = inner.text("display_name", Text { most: 150, ..Text::required() });
        let username = inner.text("username", Text { most: 150, ..Text::required() });
        let email = inner.email("email", 254);
        let password = inner.text("password", Text { most: 4096, trim: false, ..Text::required() });
        if inner.errors.is_empty() {
            admin = name.zip(username).zip(email.zip(password));
        } else {
            fields.errors.insert("admin".into(), Value::Object(inner.errors));
        }
    }
    let (mut site_name, mut tagline, mut storage) = (None, None, None);
    if let Some(group) = fields.group("site", false) {
        let mut inner = Fields::of(group);
        site_name = inner.text("name", Text { most: 60, required: false, ..Text::required() });
        tagline = inner.text("tagline", Text { most: 160, ..Text::optional() });
        storage = inner.number("storage_limit_gb", Some((1, 1_000_000)), true);
        if !inner.errors.is_empty() {
            fields.errors.insert("site".into(), Value::Object(inner.errors));
        }
    }
    fields.done()?;
    if version != Some(TERMS_VERSION) {
        return Err(Error::Invalid(json!({ "terms_version": "條款已更新，請重新閱讀後再同意。" })));
    }
    let Some(((name, username), (email, password))) = admin else { return Err(Error::Broken("管理員資料不完整")) };
    let email = email.to_lowercase();

    let (name_taken, email_taken) = User::taken(&app.pool, &username, &email).await?;
    let mut problems = json!({});
    if !is_username(&username) {
        problems["username"] = json!(["輸入合法的使用者名稱。只能包含字母、數字和 @/./+/-/_ 符號。"]);
    } else if name_taken {
        problems["username"] = json!(["一個相同名稱的使用者已經存在。"]);
    }
    if email_taken {
        problems["email"] = json!(["包含 Email address 的 使用者 已經存在。"]);
    }
    if problems != json!({}) {
        return Err(Error::Invalid(problems));
    }
    let mut user = User::new(username, email, name, Role::Admin, String::new());
    let weak = passwords::problems(&password, &user.person());
    if !weak.is_empty() {
        return Err(Error::Invalid(json!({ "password": weak })));
    }
    user.password = django::hash_password(&password).await;

    let mut tx = app.pool.begin().await?;
    // 同時送出兩次時，只有一位能成為第一個管理員。
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('knowledge-hub:bootstrap'))").execute(&mut *tx).await?;
    let open: Option<i64> = sqlx::query_scalar("SELECT id FROM users_setupstate WHERE id = 1 AND completed_at IS NULL FOR UPDATE")
        .fetch_optional(&mut *tx)
        .await?;
    if open.is_none() || has_admin(&mut tx).await? {
        return Ok(gone());
    }
    if let Err(error) = user.insert(&mut tx).await {
        if error.as_database_error().is_some_and(|error| error.is_unique_violation()) {
            return Err(Error::Invalid(json!({ "username": "帳號或 Email 已經被使用。" })));
        }
        return Err(error.into());
    }
    user.confirm_email(&mut tx).await?;
    Site::lock(&mut tx).await?;
    sqlx::query(
        "UPDATE documents_sitesettings SET name = coalesce($1, name), tagline = coalesce($2, tagline), storage_limit = coalesce($3, storage_limit),
                require_admin_mfa = true, updated_by_id = $4, updated_at = now() WHERE id = 1",
    )
    .bind(site_name)
    .bind(tagline)
    .bind(storage.map(|gb| gb * 1024 * 1024 * 1024))
    .bind(user.id)
    .execute(&mut *tx)
    .await?;
    audit(&mut tx, "admin_bootstrapped", user.id, Some(user.id), json!({ "via": "setup", "terms_version": TERMS_VERSION })).await?;
    close(&app, &mut tx).await?;
    accounts::greet(&mut tx, user.id).await?;
    tx.commit().await?;
    remember(&app);
    visit.sign_in(user);
    visit.take(PERMIT);
    Ok((StatusCode::CREATED, Json(json!({ "done": true, "next": "/app/admin/" }))).into_response())
}
