//! 備份服務（`km-rust backup-worker`）。對應 backups/worker.py：網站只排工作，實際的備份、刪除、還原和重設都在這裡做。

use std::{
    fmt::Display,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use sqlx::{FromRow, PgConnection, types::Json};
use uuid::Uuid;

use crate::{
    App, backup_schedule as schedule,
    backup_store::{self as store, Failure, Outcome, Source, Step},
    notices::{self, Message},
    restore,
    users::audit,
};

const PAGE: &str = "/app/admin/maintenance/";
const INTERRUPTED: &str = "備份服務在工作進行中重新啟動，這次的工作沒有完成。";
const UNEXPECTED: &str = "發生未預期的錯誤，詳情請看 backup 服務的日誌。";

#[derive(FromRow, Clone)]
pub struct Job {
    pub id: i64,
    pub kind: String,
    pub source: String,
    pub name: String,
    pub requested_by_id: Option<Uuid>,
    pub options: Json<Value>,
    pub person: Option<String>,
}

const JOB: &str =
    "SELECT j.id, j.kind, j.source, j.name, j.requested_by_id, j.options, coalesce(nullif(u.display_name, ''), u.username) AS person
    FROM backups_backupjob j LEFT JOIN users_user u ON u.id = j.requested_by_id ";

/// 工作怎麼結束；失敗時是給人看的原因。
pub type Ended = Result<(), String>;

impl Job {
    pub async fn load(app: &App, id: i64) -> sqlx::Result<Job> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{JOB} WHERE j.id = $1"))).bind(id).fetch_one(&app.pool).await
    }

    /// 最早排入的工作，標成進行中。
    async fn claim(app: &App) -> sqlx::Result<Option<Job>> {
        let mut db = app.pool.begin().await?;
        let sql = format!("{JOB} WHERE j.status = 'queued' ORDER BY j.created_at LIMIT 1 FOR UPDATE OF j SKIP LOCKED");
        let job: Option<Job> = sqlx::query_as(sqlx::AssertSqlSafe(sql)).fetch_optional(&mut *db).await?;
        if let Some(job) = &job {
            sqlx::query("UPDATE backups_backupjob SET status = 'running', started_at = now() WHERE id = $1")
                .bind(job.id)
                .execute(&mut *db)
                .await?;
        }
        db.commit().await?;
        Ok(job)
    }

    /// 還原或重設之後，這筆工作可能已經不在資料庫裡了。
    async fn close(&self, db: &mut PgConnection, ended: &Ended) -> sqlx::Result<()> {
        sqlx::query("UPDATE backups_backupjob SET status = $2, error = $3, finished_at = now() WHERE id = $1")
            .bind(self.id)
            .bind(if ended.is_ok() { "done" } else { "failed" })
            .bind(ended.as_ref().err().map_or("", String::as_str))
            .execute(db)
            .await
            .map(drop)
    }
}

/// 沒有預期到的錯誤，細節只寫進記錄。
fn explain(job: &Job, failure: Failure) -> String {
    match failure {
        Failure::Told(text) => text,
        Failure::Broken(text) => {
            eprintln!("工作 {}（{}）失敗：{text}", job.id, job.kind);
            UNEXPECTED.into()
        }
    }
}

/// 執行一個已經標成進行中的工作。`say` 收到每一步的說明，`protect` 是這次不可以清掉的備份。
pub async fn execute(app: &App, job: &mut Job, say: fn(&dyn Display), protect: &str) -> sqlx::Result<Ended> {
    if job.kind == "restore" || job.kind == "reset" {
        return run_site_operation(app, job).await;
    }
    let done = carry_out(app, job, say, protect).await;
    let ended = done.map_err(|failure| explain(job, failure));
    let mut db = app.pool.begin().await?;
    job.close(&mut db, &ended).await?;
    if job.kind == "create" {
        tell(&mut db, job, &ended).await?;
    }
    if let Some(user) = job.requested_by_id {
        let what = if job.kind == "create" { "backup_create" } else { "backup_delete" };
        match &ended {
            Ok(()) => audit(&mut db, what, user, Some(user), json!({ "backup": job.name })).await?,
            Err(error) => {
                let details = json!({ "backup": job.name, "error": error });
                audit(&mut db, &format!("{what}_failed"), user, Some(user), details).await?;
            }
        }
    }
    db.commit().await?;
    Ok(ended)
}

async fn carry_out(app: &App, job: &mut Job, say: fn(&dyn Display), protect: &str) -> Outcome<()> {
    let _held = match store::try_hold(app)? {
        Some(held) => held,
        None => {
            say(&"等待其他備份、刪除或還原完成…");
            store::hold(app).await?
        }
    };
    if job.kind == "create" {
        let source = Source::from_name(&job.source).unwrap_or(Source::Admin);
        let nobody = if source == Source::Schedule { "" } else { "start.sh" };
        let actor = job.person.clone().unwrap_or_else(|| nobody.into());
        let id = job.id;
        let progress = |step: Step| {
            let (column, value) = match step {
                Step::Named(name) => ("name", name),
                Step::At(step) => {
                    say(&match step {
                        "dump" => "匯出資料庫",
                        "snapshot" => "建立檔案快照",
                        _ => "檢查並完成",
                    });
                    ("step", step.to_string())
                }
            };
            async move {
                let sql = format!("UPDATE backups_backupjob SET {column} = $2 WHERE id = $1");
                if let Err(error) = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(id).bind(value).execute(&app.pool).await {
                    eprintln!("無法記錄備份的進度：{error}");
                }
            }
        };
        let made = store::create(app, source, &actor, protect, progress).await;
        // 失敗時也要知道原本是哪一份。
        job.name = sqlx::query_scalar("SELECT name FROM backups_backupjob WHERE id = $1").bind(id).fetch_one(&app.pool).await?;
        made?;
    } else {
        store::remove(app, &job.name)?;
    }
    store::refresh(app).await
}

async fn tell(db: &mut PgConnection, job: &Job, ended: &Ended) -> sqlx::Result<()> {
    let name = if job.name.is_empty() { "備份" } else { &job.name };
    if let Err(error) = ended {
        let message = Message::new("備份失敗", format!("{name} 沒有完成：{error}"), PAGE);
        return notices::raise(db, "backup", "backup_failed", message).await;
    }
    notices::resolve(db, "backup", "backup_failed", Message::new("備份", format!("{name} 完成。"), PAGE)).await?;
    let message = Message::new("備份完成", format!("{name}（{}）。", Source::label(&job.source)), PAGE);
    notices::notify(db, "backup_done", message, None).await
}

// ---- 還原與重設 ------------------------------------------------------------------------------

/// 結果在 last-operation.json；工作和要求的人可能都不在新的資料庫裡了，還在才寫。
async fn run_site_operation(app: &App, job: &Job) -> sqlx::Result<Ended> {
    let actor = job.person.clone().unwrap_or_else(|| job.options["actor"].as_str().unwrap_or("").into());
    let result = match store::hold(app).await {
        Ok(_held) => restore::run(app, &job.kind, &job.name, &actor, &job.options).await,
        Err(failure) => Err(failure),
    };
    let (result, ended) = match result {
        Ok(result) => {
            let error = result["error"].as_str().unwrap_or("").to_string();
            let ended = if result["status"] == "done" { Ok(()) } else { Err(error) };
            (Some(result), ended)
        }
        Err(failure) => (None, Err(explain(job, failure))),
    };
    let mut db = app.pool.begin().await?;
    if let Some(result) = &result {
        tell_operation(&mut db, &job.kind, result).await?;
    }
    job.close(&mut db, &ended).await?;
    let person: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM users_user WHERE id = $1").bind(job.requested_by_id).fetch_optional(&mut *db).await?;
    if let Some(user) = person {
        let error = ended.as_ref().err().map_or("", String::as_str);
        let (action, name) = match &result {
            None => ("backup_delete_failed".to_string(), job.name.as_str()),
            Some(result) => {
                let name = if job.name.is_empty() { result["pre"].as_str().unwrap_or("") } else { &job.name };
                (format!("site_{}{}", job.kind, if ended.is_ok() { "" } else { "_failed" }), name)
            }
        };
        audit(&mut db, &action, user, Some(user), json!({ "backup": name, "error": error })).await?;
    }
    db.commit().await?;
    Ok(ended)
}

async fn tell_operation(db: &mut PgConnection, kind: &str, result: &Value) -> sqlx::Result<()> {
    let what = if kind == "restore" { "還原" } else { "重設網站" };
    let text = |name: &str| result[name].as_str().unwrap_or("");
    let message = if text("status") == "done" {
        let body = if kind == "restore" {
            format!("還原到 {}。", text("backup"))
        } else {
            "網站已清空，首次設定精靈已開啟。".into()
        };
        Message::new(format!("{what}完成"), body, PAGE)
    } else {
        let undone = match text("undone") {
            "rolled_back" => "已自動換回原本的狀態。",
            "nothing_changed" => "網站維持原本的狀態。",
            _ => "",
        };
        Message::new(format!("{what}沒有成功"), format!("{}{undone}", text("error")), PAGE)
    };
    notices::notify(db, "site_operation_done", message, None).await
}

// ---- 服務 ----------------------------------------------------------------------------------

/// 重新啟動之後：進行到一半的工作已經中斷，做到一半的備份也清掉。
///
/// 還原之後的資料庫裡，會有「正在做這份備份」的工作，因為是做到一半時匯出的；那份備份在磁碟上，所以算完成。
async fn recover(app: &App) -> Outcome<()> {
    let _held = store::hold(app).await?;
    if let Some(result) = restore::recover(app).await? {
        let mut db = app.pool.acquire().await?;
        tell_operation(&mut db, result["operation"].as_str().unwrap_or("restore"), &result).await?;
    }
    store::remove_unfinished(app);
    let finished = store::names(app, "");
    let jobs: Vec<Job> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{JOB} WHERE j.status = 'running' ORDER BY j.id"))).fetch_all(&app.pool).await?;
    for job in jobs {
        let is_done = job.kind == "create" && finished.contains(&job.name);
        sqlx::query(
            "UPDATE backups_backupjob SET status = $2, step = CASE WHEN $2 = 'done' THEN 'finish' ELSE step END, error = $3, finished_at = now()
             WHERE id = $1",
        )
        .bind(job.id)
        .bind(if is_done { "done" } else { "failed" })
        .bind(if is_done { "" } else { INTERRUPTED })
        .execute(&app.pool)
        .await?;
        if job.source == "schedule" && job.kind == "create" {
            schedule::finished(app, &job.name, is_done).await?;
        }
    }
    store::refresh(app).await
}

/// messenger 沒有掛載備份的資料夾，要靠這裡回報的磁碟空間提醒。
async fn heartbeat(app: &App) -> sqlx::Result<()> {
    let disk = store::disk(app).ok();
    sqlx::query(
        "INSERT INTO backups_backupstate (id, used_bytes, worker_seen_at, disk_total_bytes, disk_free_bytes) VALUES (1, 0, now(), $1, $2)
         ON CONFLICT (id) DO UPDATE SET worker_seen_at = now(), disk_total_bytes = coalesce($1, backups_backupstate.disk_total_bytes),
            disk_free_bytes = coalesce($2, backups_backupstate.disk_free_bytes)",
    )
    .bind(disk.map(|disk| disk.0))
    .bind(disk.map(|disk| disk.1))
    .execute(&app.pool)
    .await
    .map(drop)
}

async fn step(app: &App, beat: &mut Option<Instant>) -> sqlx::Result<bool> {
    if beat.is_none_or(|beat| beat.elapsed() >= Duration::from_secs(15)) {
        heartbeat(app).await?;
        *beat = Some(Instant::now());
    }
    if let Err(failure) = schedule::tick(app).await {
        // 其他人要求的工作照常進行。
        eprintln!("無法檢查自動備份：{}", failure.text());
    }
    let Some(mut job) = Job::claim(app).await? else { return Ok(false) };
    println!("開始工作 {}（{}）", job.id, job.kind);
    let ended = execute(app, &mut job, |_| (), "").await?;
    if job.source == "schedule"
        && job.kind == "create"
        && let Err(failure) = schedule::finished(app, &job.name, ended.is_ok()).await
    {
        eprintln!("無法記錄自動備份的結果：{}", failure.text());
    }
    match ended {
        Ok(()) => println!("工作 {}：完成 {}", job.id, job.name),
        Err(error) => println!("工作 {}：失敗 {} {error}", job.id, job.name),
    }
    Ok(true)
}

pub async fn run(app: App) -> Result<(), Box<dyn std::error::Error>> {
    recover(&app).await.map_err(|failure| failure.text().to_string())?;
    println!("backup 服務已啟動");
    let mut beat = None;
    loop {
        let is_busy = step(&app, &mut beat).await.unwrap_or_else(|error| {
            // 資料庫重新啟動時會暫時連不上，之後再試。
            eprintln!("這一輪沒有完成：{error}");
            false
        });
        if !is_busy {
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    }
}
