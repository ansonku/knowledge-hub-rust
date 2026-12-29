//! 還原備份或重設網站。對應 backups/engine.py，在備份服務裡執行；進行中網站只顯示維護頁。
//!
//! ```text
//! 還原：檢查 → 備份目前的狀態 → 重建資料庫並匯入 → 換掉文件 → 收尾
//! 重設：備份目前的狀態（可以略過）→ 重建資料庫 → 清空文件 → 建立新的資料，重新開放首次設定
//! ```
//!
//! 開始變動之後才失敗的，用一開始做的備份換回來。結果寫在 last-operation.json，因為記錄工作的資料庫可能已經換掉了。
//!
//! documents/ 和 documents/videos/ 是掛載點，不能改名，所以搬動的是裡面的東西。

use std::{
    fs::{self, File, Permissions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Stdio,
};

use flate2::read::GzDecoder;
use serde_json::{Map, Value, json};

use crate::{
    App,
    backup_store::{self as store, DUMP, Failure, INITIAL, Outcome, SCHEMA, Server, Source, told},
    files, schema, setup,
    shared_state::{self, LAST_OPERATION, MAINTENANCE},
    system, videos,
};

/// documents/ 底下由其他容器另外掛載的資料夾。
const MOUNTED: &str = "videos";

// ---- 資料庫 ----------------------------------------------------------------------------------

/// 刪掉整個資料庫再建立空的；其他程式的連線會中斷，之後自動重連。
async fn recreate_database(app: &App) -> Outcome<()> {
    let server = Server::of(app)?;
    store::blocking(move || {
        let name = server.database.replace('"', "\"\"");
        let mut command = server.command("psql", "postgres");
        command.args(["-q", "-v", "ON_ERROR_STOP=1", "-c", &format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)")]);
        command.args(["-c", &format!("CREATE DATABASE \"{name}\"")]);
        let done = command.stdin(Stdio::null()).output()?;
        if done.status.success() { Ok(()) } else { told(format!("無法重建資料庫：{}", store::ending(&done.stderr, done.status))) }
    })
    .await
}

/// 把一份 SQL 交給 psql，任何一句失敗就停止。`at_once` 時整份是一個交易，失敗就什麼都不留下。
async fn import(app: &App, mut sql: impl Read + Send + 'static, at_once: bool) -> Outcome<()> {
    let server = Server::of(app)?;
    store::blocking(move || {
        let mut command = server.command("psql", &server.database);
        command.args(["-q", "-v", "ON_ERROR_STOP=1"]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
        if at_once {
            command.arg("--single-transaction");
        }
        let mut process = command.spawn()?;
        let mut input = process.stdin.take().ok_or(Failure::Broken("psql 沒有輸入".into()))?;
        // psql 遇到錯誤就會停止，原因在它的訊息裡。
        let copied = io::copy(&mut sql, &mut input).and_then(|_| input.flush());
        drop(input);
        let done = process.wait_with_output()?;
        if !done.status.success() {
            return told(format!("匯入資料庫失敗：{}", store::ending(&done.stderr, done.status)));
        }
        Ok(copied?)
    })
    .await
}

async fn import_backup(app: &App, name: &str) -> Outcome<()> {
    import(app, GzDecoder::new(File::open(store::path_of(app, name)?.join(DUMP))?), false).await?;
    // 較舊的備份要補上之後才有的資料表和欄位。
    schema::prepare(app).await.map(drop)
}

/// Django 執行 migrate 時會做的事：全新資料庫的結構和一開始的資料。
pub async fn import_new(app: &App) -> Outcome<()> {
    import(app, SCHEMA.as_bytes().chain(&b"\n"[..]).chain(INITIAL.as_bytes()), true).await
}

/// 資料庫換掉之後的收尾；所有人都要重新登入。
async fn after_database(app: &App) -> Outcome<()> {
    sqlx::query("DELETE FROM django_session").execute(&app.pool).await?;
    setup::prepare(app).await.map_err(|error| Failure::Broken(error.to_string()))?;
    let videos = app.config.documents.join(MOUNTED);
    files::folder(&videos)?;
    videos::open_folder(&app.config.documents)?;
    // 還原的資料庫裡，還有匯出當時正在進行的工作。
    sqlx::query(
        "UPDATE backups_backupjob SET status = CASE WHEN kind = 'create' AND name = ANY($1) THEN 'done' ELSE 'failed' END,
            error = CASE WHEN kind = 'create' AND name = ANY($1) THEN '' ELSE '這筆工作在還原或重設時中斷。' END, finished_at = now()
         WHERE status = 'running'",
    )
    .bind(store::names(app, ""))
    .execute(&app.pool)
    .await?;
    store::refresh(app).await?;
    // 排程是備份當時的，從那時到現在的時間都已經過去了。
    sqlx::query(
        "UPDATE backups_backupschedule SET handled_until = NULL, next_run_at = NULL, retries = 0, retry_at = NULL, prune_now = false,
            last_ok_at = now() WHERE id = 1",
    )
    .execute(&app.pool)
    .await?;
    sqlx::query("UPDATE backups_backupstate SET worker_seen_at = now() WHERE id = 1").execute(&app.pool).await?;
    Ok(())
}

/// 備份來自密鑰不同的主機時，沒有人能通過雙因素驗證；全部清掉，讓大家重新設定。回傳有沒有清掉。
async fn clear_unreadable_mfa(app: &App) -> Outcome<bool> {
    let secrets: Vec<Option<String>> =
        sqlx::query_scalar("SELECT data->>'secret' FROM mfa_authenticator WHERE type = 'totp'").fetch_all(&app.pool).await?;
    if secrets.iter().all(|secret| app.config.mfa.decrypt(secret.as_deref().unwrap_or("")).is_some()) {
        return Ok(false);
    }
    sqlx::query("DELETE FROM mfa_authenticator").execute(&app.pool).await?;
    Ok(true)
}

// ---- 檔案 ------------------------------------------------------------------------------------

fn entries(folder: &Path) -> io::Result<Vec<fs::DirEntry>> {
    fs::read_dir(folder)?.collect()
}

/// 搬動；不在同一個掛載點時先複製再刪除。
fn shift(from: &Path, to: &Path) -> io::Result<()> {
    match fs::rename(from, to) {
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {}
        done => return done,
    }
    if fs::symlink_metadata(from)?.is_dir() {
        fs::create_dir(to)?;
        for entry in entries(from)? {
            shift(&entry.path(), &to.join(entry.file_name()))?;
        }
        fs::set_permissions(to, Permissions::from_mode(fs::metadata(from)?.mode() & 0o7777))?;
        fs::remove_dir(from)
    } else {
        store::place(from, to, &mut true)?;
        fs::remove_file(from)
    }
}

/// 把 documents/ 裡的東西都搬到 trash。
fn empty_documents(documents: &Path, trash: &Path) -> io::Result<()> {
    fs::create_dir_all(trash)?;
    for entry in entries(documents)? {
        let target = trash.join(entry.file_name());
        if entry.file_name() == MOUNTED && entry.path().is_dir() {
            fs::create_dir_all(&target)?;
            for item in entries(&entry.path())? {
                shift(&item.path(), &target.join(item.file_name()))?;
            }
        } else {
            shift(&entry.path(), &target)?;
        }
    }
    Ok(())
}

/// 把備份裡的檔案連結到清空的 documents/。
fn fill_documents(documents: &Path, saved: &Path) -> io::Result<()> {
    let put = |from: &Path, to: &Path| if from.is_dir() { store::snapshot(from, to).map(drop) } else { store::place(from, to, &mut false) };
    for entry in entries(saved)? {
        let target = documents.join(entry.file_name());
        if entry.file_name() == MOUNTED && entry.path().is_dir() && target.is_dir() {
            for item in entries(&entry.path())? {
                put(&item.path(), &target.join(item.file_name()))?;
            }
            fs::set_permissions(&target, Permissions::from_mode(entry.metadata()?.mode() & 0o7777))?;
        } else {
            put(&entry.path(), &target)?;
        }
    }
    Ok(())
}

async fn empty(app: &App, trash: &Path) -> Outcome<()> {
    let (documents, trash) = (app.config.documents.clone(), trash.to_path_buf());
    store::blocking(move || Ok(empty_documents(&documents, &trash)?)).await
}

async fn fill(app: &App, name: &str) -> Outcome<()> {
    let (documents, saved) = (app.config.documents.clone(), store::path_of(app, name)?.join("documents"));
    store::blocking(move || Ok(fill_documents(&documents, &saved)?)).await
}

// ---- 執行 ------------------------------------------------------------------------------------

/// 進行中的操作，每一步都寫進 maintenance.json：維護頁靠它顯示進度，服務中斷後也靠它知道要換回什麼。
struct Operation<'a> {
    app: &'a App,
    flag: Map<String, Value>,
    trash: PathBuf,
}

impl Operation<'_> {
    fn new(app: &App, flag: Map<String, Value>) -> Operation<'_> {
        Operation { app, flag, trash: app.config.backups.join(format!(".trash-{}", store::stamp())) }
    }

    fn text(&self, name: &str) -> String {
        self.flag.get(name).and_then(Value::as_str).unwrap_or("").to_string()
    }

    fn set(&mut self, name: &str, value: &str) -> Outcome<()> {
        self.flag.insert(name.into(), json!(value));
        Ok(shared_state::write(self.app, MAINTENANCE, &Value::Object(self.flag.clone()))?)
    }

    /// 已經開始變動，失敗時要換回來。
    fn has_changed(&self) -> bool {
        ["database", "files", "migrate", "rollback"].contains(&self.text("step").as_str())
    }

    async fn go(&mut self, skip_backup: bool, result: &mut Map<String, Value>) -> Outcome<()> {
        let (app, name, is_restore) = (self.app, self.text("backup"), self.text("operation") == "restore");
        if is_restore {
            check(app, &name).await?;
        }
        if !skip_backup {
            self.set("step", "backup")?;
            let actor = Some(self.text("actor")).filter(|actor| !actor.is_empty()).unwrap_or_else(|| "管理中心".into());
            let source = if is_restore { Source::PreRestore } else { Source::PreReset };
            let made = store::create(app, source, &actor, &name, |_| std::future::ready(())).await?;
            self.set("pre", &made)?;
        }
        self.set("step", "database")?;
        recreate_database(app).await?;
        if is_restore {
            import_backup(app, &name).await?;
        } else {
            import_new(app).await?;
        }
        self.set("step", "files")?;
        empty(app, &self.trash).await?;
        if is_restore {
            fill(app, &name).await?;
        }
        self.set("step", "migrate")?;
        after_database(app).await?;
        if is_restore {
            result.insert("mfa_cleared".into(), json!(clear_unreadable_mfa(app).await?));
        }
        let files = system::check_storage(app).await.map_err(|error| Failure::Broken(format!("{error:?}")))?;
        result.insert("status".into(), json!("done"));
        result.insert("missing".into(), files["missing"].clone());
        result.insert("extra".into(), files["unreferenced"].clone());
        let _ = fs::remove_dir_all(&self.trash);
        Ok(())
    }

    /// 換回一開始的備份；沒有備份的重設就做完它。
    async fn undo(&mut self) -> Value {
        let kept = self.trash.file_name().map(|name| name.to_string_lossy().into_owned());
        match self.try_undo().await {
            Ok("finished_reset") => json!({ "undone": "finished_reset", "kept": kept }),
            Ok(undone) => json!({ "undone": undone }),
            Err(failure) => json!({ "undone": "failed", "undo_error": failure.text(), "kept": kept }),
        }
    }

    async fn try_undo(&mut self) -> Outcome<&'static str> {
        let (app, pre) = (self.app, self.text("pre"));
        if !pre.is_empty() {
            self.set("step", "rollback")?;
            let mut again = self.trash.clone().into_os_string();
            again.push("-rollback");
            recreate_database(app).await?;
            import_backup(app, &pre).await?;
            empty(app, Path::new(&again)).await?;
            fill(app, &pre).await?;
            after_database(app).await?;
            let _ = fs::remove_dir_all(&self.trash);
            let _ = fs::remove_dir_all(again);
            return Ok("rolled_back");
        }
        if self.text("operation") != "reset" {
            // 還原一定會先備份，走到這裡代表標記不完整。
            return Err(Failure::Broken("沒有可以換回的備份".into()));
        }
        recreate_database(app).await?;
        import_new(app).await?;
        empty(app, &self.trash).await?;
        after_database(app).await?;
        Ok("finished_reset")
    }

    /// 需要時換回來，寫下結果，結束維護。
    async fn finish(mut self, mut result: Map<String, Value>, extra: Map<String, Value>) -> Outcome<Value> {
        if result["status"] != "done" {
            let undone = if self.has_changed() { self.undo().await } else { json!({ "undone": "nothing_changed" }) };
            result.extend(undone.as_object().cloned().unwrap_or_default());
        }
        result.insert("pre".into(), self.flag.get("pre").cloned().unwrap_or_default());
        result.insert("finished_at".into(), json!(store::now_text()));
        result.extend(extra);
        let result = Value::Object(result);
        // 結果寫不下來，也要結束維護，網站才能繼續使用。
        let written = shared_state::write(self.app, LAST_OPERATION, &result);
        shared_state::remove(self.app, MAINTENANCE)?;
        written?;
        Ok(result)
    }
}

async fn check(app: &App, name: &str) -> Outcome<()> {
    let checked = store::check(app, name).await?;
    if !checked.problems.is_empty() {
        return told(format!("{name} 不完整，不能用來還原：{}", checked.problems.join(" ")));
    }
    if !checked.newer.is_empty() {
        return told(format!("{name} 比目前的程式新（有目前程式沒有的資料庫遷移），請先更新到備份時的版本再還原。"));
    }
    if !checked.too_old.is_empty() {
        return told(format!("{name} 太舊，無法更新到目前的資料庫結構，請用 Django 版還原。"));
    }
    Ok(())
}

/// 還原 `name` 或重設網站，要先拿到鎖。所有的失敗都寫在回傳的結果裡，結果也存成 last-operation.json。
pub async fn run(app: &App, operation: &str, name: &str, actor: &str, options: &Value) -> Outcome<Value> {
    let started = store::now_text();
    let common = json!({ "operation": operation, "backup": name, "actor": actor, "started_at": started });
    let common = common.as_object().cloned().unwrap_or_default();
    let (mut flag, mut result) = (common.clone(), common);
    flag.extend([("step".to_string(), Value::Null), ("pre".to_string(), Value::Null)]);
    result.insert("status".into(), json!("failed"));
    // 發給瀏覽器的憑證，只有雜湊值。
    let extra = options.as_object().into_iter().flatten().filter(|(key, _)| key.starts_with("pass_") || key.starts_with("takeover_"));
    let extra: Map<String, Value> = extra.map(|(key, value)| (key.clone(), value.clone())).collect();
    let skip_backup = operation == "reset" && options["skip_backup"] == true;

    shared_state::remove(app, LAST_OPERATION)?;
    let mut operation = Operation::new(app, flag);
    if let Err(failure) = operation.go(skip_backup, &mut result).await {
        let error = match failure {
            Failure::Told(text) => text,
            Failure::Broken(text) => format!("發生未預期的錯誤：{text}"),
        };
        result.insert("status".into(), json!("failed"));
        result.insert("error".into(), json!(error));
    }
    operation.finish(result, extra).await
}

/// 服務啟動時：上次進行到一半就中斷的還原或重設，當成失敗處理。
pub async fn recover(app: &App) -> Outcome<Option<Value>> {
    let Some(Value::Object(flag)) = shared_state::read(app, MAINTENANCE) else { return Ok(None) };
    let operation = Operation::new(app, flag);
    let kind = Some(operation.text("operation")).filter(|kind| !kind.is_empty()).unwrap_or_else(|| "restore".into());
    let result = json!({
        "operation": kind, "backup": operation.text("backup"), "actor": operation.text("actor"), "started_at": operation.flag.get("started_at"),
        "status": "failed", "pre": operation.flag.get("pre"), "error": "backup 服務在進行中重新啟動，這次的操作沒有完成。",
    });
    operation.finish(result.as_object().cloned().unwrap_or_default(), Map::new()).await.map(Some)
}
