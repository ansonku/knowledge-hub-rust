//! 在主機上執行的指令，以及網站啟動時的整理。名稱、輸出和結束碼與 Django 的 manage.py 相同。

use std::{
    io::{BufRead, Write},
    path::Path,
    time::Duration,
};

use serde_json::{Value, json};

use crate::{
    App,
    backup_store::Failure,
    django, files, images,
    input::is_email,
    link_check, passwords, schema, setup,
    shared_state::{self, MAINTENANCE},
    system,
    users::{Role, User, audit, is_username},
    videos,
    web::Error,
};

pub const USAGE: &str = "用法：km-rust [指令]，不加指令時啟動網站
  messenger                                Telegram 服務
  backup-worker                            備份服務
  backup …                                 立即備份、列出、檢查備份
  migrate                                  建立或更新資料庫結構（啟動網站時會自動執行）
  create-hub-admin 使用者名稱 電子郵件       建立第一個管理員
  reset-hub-mfa 電子郵件 --reason 原因       關閉一個帳號的雙因素驗證
  check-document-storage [--quarantine]    比對資料庫和實際的檔案
  check-links                              列出失效的連結，有失效時結束碼是 1
  collect-unused-images [--dry-run]        清掉沒有使用的圖片和影片
  finish-document-deletions                完成中斷的永久刪除
  index-document-search                    補上搜尋文字
  clear-comments                           清理留言的暫存資料
  health                                   網站正常時結束碼是 0（給 Docker 使用）";

/// 失敗的說明，結束碼是 1。
struct Stop(String);

impl From<sqlx::Error> for Stop {
    fn from(error: sqlx::Error) -> Stop {
        Stop(error.to_string())
    }
}

impl From<Failure> for Stop {
    fn from(failure: Failure) -> Stop {
        Stop(failure.text().into())
    }
}

impl From<Error> for Stop {
    fn from(error: Error) -> Stop {
        // 轉成回應時，細節會寫進記錄。
        let _ = axum::response::IntoResponse::into_response(error);
        Stop("執行失敗".into())
    }
}

type Done = Result<(), Stop>;

fn stop<T>(text: impl Into<String>) -> Result<T, Stop> {
    Err(Stop(text.into()))
}

/// 執行一個指令，回傳結束碼。
pub async fn run(app: &App, name: &str, arguments: &[String]) -> i32 {
    let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let done = match (name, words.as_slice()) {
        ("migrate", []) => migrate(app).await,
        ("create-hub-admin", [username, email]) => create_admin(app, username, email).await,
        ("reset-hub-mfa", [email, "--reason", reason] | ["--reason", reason, email]) => reset_mfa(app, email, reason).await,
        ("check-document-storage", []) => check_storage(app, false).await,
        ("check-document-storage", ["--quarantine"]) => check_storage(app, true).await,
        ("check-links", []) => check_links(app).await,
        ("collect-unused-images", []) => collect(app, false).await,
        ("collect-unused-images", ["--dry-run"]) => collect(app, true).await,
        ("finish-document-deletions", []) => finish_deletions(app).await,
        ("index-document-search", []) => index(app).await,
        _ => {
            eprintln!("{USAGE}");
            return 2;
        }
    };
    match done {
        Ok(()) => 0,
        Err(Stop(text)) => {
            if !text.is_empty() {
                eprintln!("{text}");
            }
            1
        }
    }
}

/// 給 Docker 的 healthcheck 使用：映像檔裡沒有 curl。
pub fn health(listen: &str) -> i32 {
    let port = listen.rsplit_once(':').map_or("8000", |(_, port)| port);
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(3))).build().into();
    i32::from(agent.get(format!("http://127.0.0.1:{port}/api/health")).call().is_err())
}

// ---- 啟動時 ----------------------------------------------------------------------------------

/// 網站開始服務以前的準備。資料庫連不上，或正在還原時，過一會再試。
pub async fn start(app: &App) -> Result<(), Failure> {
    if shared_state::read(app, MAINTENANCE).is_some() {
        // 備份服務正在換掉資料庫，這時不能動它。
        return Err(Failure::Broken("正在還原或重設".into()));
    }
    for done in schema::prepare(app).await? {
        println!("更新資料庫：{done}");
    }
    setup::prepare(app).await.map_err(|error| Failure::Broken(error.to_string()))?;
    files::folder(&app.config.documents.join("videos")).and_then(|()| videos::open_folder(&app.config.documents))?;
    // 以下的整理失敗也不影響網站使用，管理中心的維護可以再做一次。
    for (what, done) in [
        ("補上搜尋文字", index(app).await),
        ("完成永久刪除", finish_deletions(app).await),
        ("清理沒有使用的檔案", collect(app, false).await),
    ] {
        if let Err(Stop(error)) = done {
            eprintln!("啟動時{what}失敗：{error}");
        }
    }
    Ok(())
}

// ---- 指令 ------------------------------------------------------------------------------------

async fn migrate(app: &App) -> Done {
    let done = schema::prepare(app).await?;
    done.iter().for_each(|done| println!("更新資料庫：{done}"));
    if done.is_empty() {
        println!("資料庫已經是最新的結構。");
    }
    Ok(())
}

/// 不顯示輸入的內容；不是在終端機執行時，從標準輸入讀一行。
fn ask_password(prompt: &str) -> std::io::Result<String> {
    use rustix::termios::{LocalModes, OptionalActions, tcgetattr, tcsetattr};
    let mut line = String::new();
    if let Ok(mut terminal) = std::fs::OpenOptions::new().read(true).write(true).open("/dev/tty") {
        let before = tcgetattr(&terminal)?;
        let mut hidden = before.clone();
        hidden.local_modes.remove(LocalModes::ECHO);
        write!(terminal, "{prompt}")?;
        tcsetattr(&terminal, OptionalActions::Flush, &hidden)?;
        let read = std::io::BufReader::new(&terminal).read_line(&mut line);
        tcsetattr(&terminal, OptionalActions::Flush, &before)?;
        writeln!(terminal)?;
        read?;
    } else {
        std::io::stdin().lock().read_line(&mut line)?;
    }
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

async fn has_admin(db: impl sqlx::PgExecutor<'_>) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users_user WHERE role = 'admin' AND is_active)").fetch_one(db).await
}

async fn create_admin(app: &App, username: &str, email: &str) -> Done {
    const EXISTS: &str = "An active administrator already exists.";
    if has_admin(&app.pool).await? {
        return stop(EXISTS);
    }
    let email = email.to_lowercase();
    let mut problems = Vec::new();
    let (name_taken, email_taken) = User::taken(&app.pool, username, &email).await?;
    for (text, most) in [(username, 150), (&*email, 254)] {
        let length = text.chars().count();
        if text.is_empty() {
            problems.push("這個欄位不能為空。".to_string());
        } else if most == 150 && !is_username(text) {
            problems.push("輸入合法的使用者名稱。只能包含字母、數字和 @/./+/-/_ 符號。".into());
        } else if most == 254 && !is_email(text) {
            problems.push("請輸入有效的電子郵件地址。".into());
        }
        if length > most {
            problems.push(format!("請確認這個值至多包含 {most} 個字 (目前為 {length} 個字)。"));
        }
    }
    if name_taken {
        problems.push("一個相同名稱的使用者已經存在。".into());
    }
    if email_taken {
        problems.push("包含 Email address 的 使用者 已經存在。".into());
    }
    if !problems.is_empty() {
        return stop(problems.join(" "));
    }
    let ask = |prompt| ask_password(prompt).map_err(|error| Stop(error.to_string()));
    let password = ask("Password: ")?;
    if password != ask("Confirm password: ")? {
        return stop("Passwords do not match.");
    }
    let mut user = User::new(username.into(), email, String::new(), Role::Admin, String::new());
    let weak = passwords::problems(&password, &user.person());
    if !weak.is_empty() {
        return stop(weak.join(" "));
    }
    user.password = django::hash_password(&password).await;
    let mut tx = app.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('knowledge-hub:bootstrap'))").execute(&mut *tx).await?;
    if has_admin(&mut *tx).await? {
        return stop(EXISTS);
    }
    match user.insert(&mut tx).await {
        Err(error) if error.as_database_error().is_some_and(|error| error.is_unique_violation()) => {
            return stop("Username or email already exists.");
        }
        done => done?,
    }
    user.confirm_email(&mut tx).await?;
    audit(&mut tx, "admin_bootstrapped", user.id, None, json!({ "via": "command" })).await?;
    setup::close(app, &mut tx).await?;
    tx.commit().await?;
    println!("Administrator created.");
    Ok(())
}

async fn reset_mfa(app: &App, email: &str, reason: &str) -> Done {
    let reason = reason.trim();
    if reason.chars().count() < 4 {
        return stop("Give a reason of at least a few words.");
    }
    let mut tx = app.pool.begin().await?;
    let user: Option<User> = sqlx::query_as("SELECT * FROM users_user WHERE upper(email) = upper($1) ORDER BY id LIMIT 1 FOR UPDATE")
        .bind(email.trim())
        .fetch_optional(&mut *tx)
        .await?;
    let Some(mut user) = user else { return stop("No account has that email address.") };
    let removed = sqlx::query("DELETE FROM mfa_authenticator WHERE user_id = $1").bind(user.id).execute(&mut *tx).await?;
    if removed.rows_affected() == 0 {
        return stop("That account does not use two-factor authentication.");
    }
    user.revoke_sessions(&mut tx).await?;
    audit(&mut tx, "mfa_command_reset", user.id, None, json!({ "reason": reason })).await?;
    tx.commit().await?;
    println!(
        "Two-factor authentication is off for {}; the account was signed out everywhere. Ask them to turn it on again after signing in.",
        user.email
    );
    Ok(())
}

async fn check_storage(app: &App, quarantine: bool) -> Done {
    let found = system::compare_files(app).await?;
    if quarantine {
        let (root, unknown) = (app.config.documents.clone(), found.unreferenced.clone());
        for path in &unknown {
            if let Err(error) = set_aside(&root, path) {
                return stop(error);
            }
        }
    }
    found.unreferenced.iter().for_each(|path| println!("Unreferenced: {path}"));
    found.missing.iter().for_each(|path| eprintln!("Missing: {path}"));
    let (checked, is_complete) = (found.checked, found.missing.is_empty());
    found.lock.commit().await?;
    if !is_complete {
        return stop("Restore missing files from backup.");
    }
    println!("Checked {checked} committed version and image files.");
    Ok(())
}

/// 移到 quarantine/，不刪除。
fn set_aside(root: &Path, path: &str) -> Result<(), String> {
    let (source, target) = (root.join(path), root.join("quarantine").join(path));
    if target.exists() {
        return Err(format!("Quarantine destination already exists: {path}"));
    }
    let (Some(from), Some(to)) = (source.parent(), target.parent()) else { return Err(format!("沒有資料夾：{path}")) };
    files::folder(to)
        .and_then(|()| std::fs::rename(&source, &target))
        .and_then(|()| files::sync(from))
        .and_then(|()| files::sync(to))
        .map_err(|error| error.to_string())
}

async fn check_links(app: &App) -> Done {
    let report = link_check::scan(app, None).await?;
    let text = |value: &Value| value.as_str().map_or_else(|| value.to_string(), str::to_string);
    let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
    for document in list(&report["documents"]) {
        println!("{} ({})", text(&document["title"]), text(&document["id"]));
        for item in list(&document["issues"]) {
            let place = match item["line"].as_i64().filter(|line| *line != 0) {
                Some(line) => format!("line {line}"),
                None => format!("published v{}", item.get("published_version").map_or("None".into(), text)),
            };
            let mark = if item["severity"] == "broken" { "BROKEN " } else { "warning" };
            println!("  {mark} {place}: {} — {}", text(&item["reason"]), text(&item["text"]));
        }
    }
    let (summary, storage) = (&report["summary"], &report["storage"]);
    println!(
        "Checked {} documents: {} broken, {} warnings in {} documents. Media kept only by old versions: {} ({} bytes); used by no version: {} images, {} videos.",
        summary["checked"],
        summary["broken"],
        summary["warnings"],
        summary["documents"],
        list(&storage["old_versions"]).len(),
        storage["old_versions_bytes"],
        storage["unused"]["images"],
        storage["unused"]["videos"],
    );
    if summary["broken"].as_i64() > Some(0) { stop("") } else { Ok(()) }
}

async fn collect(app: &App, is_trial: bool) -> Done {
    let (images, videos) = if is_trial {
        (images::unused(app).await?, videos::unused(app).await?)
    } else {
        (images::collect(app).await?, videos::collect(app).await?)
    };
    let verb = if is_trial { "Would remove" } else { "Removed" };
    for (label, (count, size)) in [("images", images), ("videos", videos)] {
        println!("{verb} {count} unused {label} ({size} bytes) older than 24 hours.");
    }
    Ok(())
}

async fn finish_deletions(app: &App) -> Done {
    let done = system::retry_deletions(app).await?;
    if done["failed"] != 0 {
        eprintln!("Cleanup pending for {} documents.", done["failed"]);
    }
    Ok(())
}

async fn index(app: &App) -> Done {
    let done = system::index_missing(app).await?;
    if done["failed"] != 0 {
        eprintln!("Could not index {} versions.", done["failed"]);
    }
    Ok(())
}
