//! 管理中心的備份頁。對應 backups/api.py。網頁只讀資料庫裡的紀錄、排入工作，實際的備份由備份服務（backup_worker.rs）做。

use axum::{
    extract::{Path, Request, State},
    http::{Method, StatusCode},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Duration, NaiveTime, Utc};
use serde_json::{Map, Value, json};
use sqlx::{FromRow, PgConnection, PgPool, types::Json};
use uuid::Uuid;

use crate::{
    App, connections, django,
    input::Input,
    messaging::code_hash,
    quota::LEAST_FREE,
    shared_state::{self, LAST_OPERATION},
    site::Site,
    system::is_online,
    users::{User, audit},
    visit::Visit,
    web::{self, Answer, Error},
};

/// 各種備份最多留幾份；自動備份的份數由管理員設定。
pub const KEEP: [(&str, usize); 3] = [("full", 7), ("pre-restore", 3), ("pre-reset", 3)];
/// 重設網站的人，之後在首次設定時不用設定碼就能還原。
pub const PASS_COOKIE: &str = "hub_setup_pass";
const PASS_MINUTES: i64 = 30;
const OFFLINE: &str = "backup 服務沒有在執行，現在無法備份、刪除、還原或重設。請在主機上執行 sudo ./start.sh。";

/// 超過兩個週期又一天沒有成功。
fn is_overdue(enabled: bool, every: &str, last_ok: Option<DateTime<Utc>>) -> bool {
    let days = match every {
        "day" => 1,
        "week" => 7,
        _ => 31,
    };
    enabled && last_ok.is_some_and(|last| Utc::now() - last > Duration::days(2 * days + 1))
}

/// 自動備份太久沒有成功。
pub async fn overdue(db: &mut PgConnection) -> sqlx::Result<bool> {
    let row: Option<(bool, String, Option<DateTime<Utc>>)> =
        sqlx::query_as("SELECT enabled, every, last_ok_at FROM backups_backupschedule WHERE id = 1").fetch_optional(db).await?;
    Ok(row.is_some_and(|(enabled, every, last)| is_overdue(enabled, &every, last)))
}

/// 容易讀的檔案大小。
pub fn human(size: i64) -> String {
    let mut size = size as f64;
    for unit in ["B", "KB", "MB", "GB"] {
        if size < 1024.0 {
            return if unit == "B" { format!("{size} B") } else { format!("{size:.1} {unit}") };
        }
        size /= 1024.0;
    }
    format!("{size:.1} TB")
}

/// 系統狀態要提醒的事：上次備份失敗、服務停了，或太久沒有成功。
pub async fn health(pool: &PgPool) -> sqlx::Result<Value> {
    let seen: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT worker_seen_at FROM backups_backupstate WHERE id = 1").fetch_optional(pool).await?.flatten();
    let last: Option<(String, String)> = sqlx::query_as(
        "SELECT status, error FROM backups_backupjob WHERE kind = 'create' AND status NOT IN ('queued', 'running')
         ORDER BY finished_at DESC, id DESC LIMIT 1",
    )
    .fetch_optional(pool)
    .await?;
    Ok(json!({
        "last_failed": last.filter(|last| last.0 == "failed").map(|last| last.1),
        "worker_stopped": seen.is_some() && !is_online(seen),
        "overdue": overdue(&mut *pool.acquire().await?).await?,
    }))
}

// ---- 資料庫裡的紀錄 --------------------------------------------------------------------------

#[derive(FromRow)]
struct Job {
    id: i64,
    kind: String,
    source: String,
    status: String,
    step: String,
    name: String,
    error: String,
    person: Option<String>,
    created_at: DateTime<Utc>,
    finished_at: Option<DateTime<Utc>>,
}

/// 後面接 WHERE。
const JOB: &str =
    "SELECT j.id, j.kind, j.source, j.status, j.step, j.name, j.error, coalesce(nullif(u.display_name, ''), u.username) AS person,
    j.created_at, j.finished_at FROM backups_backupjob j LEFT JOIN users_user u ON u.id = j.requested_by_id ";

impl Job {
    async fn list(pool: &PgPool, which: &str) -> sqlx::Result<Vec<Value>> {
        let rows: Vec<Job> = sqlx::query_as(sqlx::AssertSqlSafe(format!("{JOB} {which}"))).fetch_all(pool).await?;
        Ok(rows.iter().map(Job::payload).collect())
    }

    fn payload(&self) -> Value {
        json!({
            "id": self.id, "kind": self.kind, "source": self.source, "status": self.status, "step": self.step, "name": self.name,
            "error": self.error, "requested_by": self.person, "created_at": web::time(self.created_at),
            "finished_at": self.finished_at.map(web::time),
        })
    }
}

/// 一份備份，從它的 manifest.json 抄到資料庫。
#[derive(FromRow)]
pub struct Record {
    pub name: String,
    pub kind: String,
    pub source: String,
    pub actor: String,
    pub created_at: DateTime<Utc>,
    pub hub_version: String,
    pub revision: String,
    pub db_bytes: i64,
    pub file_count: i32,
    pub file_bytes: i64,
    pub frees_bytes: i64,
    pub mode: String,
    pub members: Option<i32>,
    pub admins: Option<i32>,
    pub documents: Option<i32>,
    pub imported_at: Option<DateTime<Utc>>,
    pub imported_from: String,
}

pub fn short(revision: &str) -> String {
    revision.chars().take(7).collect()
}

impl Record {
    /// 新的在前面，名稱最後的 15 個字是建立的時間。
    pub async fn all(pool: &PgPool) -> sqlx::Result<Vec<Record>> {
        sqlx::query_as("SELECT * FROM backups_backuprecord ORDER BY right(name, 15) COLLATE \"C\" DESC, id").fetch_all(pool).await
    }

    pub async fn find(pool: &PgPool, name: &str) -> Result<Record, Error> {
        let sql = "SELECT * FROM backups_backuprecord WHERE name = $1";
        sqlx::query_as(sql).bind(name).fetch_optional(pool).await?.ok_or(Error::Missing("BackupRecord"))
    }

    pub fn imported(&self) -> Value {
        self.imported_at.map_or(Value::Null, |at| json!({ "at": web::time(at), "file": self.imported_from }))
    }

    pub fn counts(&self) -> Value {
        self.members.map_or(Value::Null, |members| json!({ "members": members, "admins": self.admins, "documents": self.documents }))
    }

    fn payload(&self) -> Value {
        json!({
            "name": self.name, "kind": self.kind, "source": self.source, "actor": self.actor, "created_at": web::time(self.created_at),
            "revision": short(&self.revision), "hub_version": self.hub_version, "db_bytes": self.db_bytes, "file_count": self.file_count,
            "file_bytes": self.file_bytes, "frees_bytes": self.frees_bytes, "mode": self.mode, "imported": self.imported(),
            "counts": self.counts(),
        })
    }
}

/// 自動備份的設定和上次的結果。
#[derive(FromRow, Clone)]
pub struct Schedule {
    pub enabled: bool,
    pub every: String,
    pub weekday: i16,
    pub day: i16,
    pub time: NaiveTime,
    pub keep: i16,
    pub prune_now: bool,
    pub handled_until: Option<DateTime<Utc>>,
    pub next_run_at: Option<DateTime<Utc>>,
    pub utc_offset_minutes: Option<i16>,
    pub retries: i16,
    pub retry_at: Option<DateTime<Utc>>,
    pub last_run_at: Option<DateTime<Utc>>,
    pub last_outcome: String,
    pub last_name: String,
    pub last_ok_at: Option<DateTime<Utc>>,
}

impl Schedule {
    pub async fn lock(db: &mut PgConnection) -> sqlx::Result<Schedule> {
        sqlx::query(
            "INSERT INTO backups_backupschedule (id, enabled, every, weekday, day, time, keep, prune_now, retries, last_outcome, last_name)
             VALUES (1, false, 'week', 6, 1, '03:00', 3, false, 0, '', '') ON CONFLICT DO NOTHING",
        )
        .execute(&mut *db)
        .await?;
        sqlx::query_as("SELECT * FROM backups_backupschedule WHERE id = 1 FOR UPDATE").fetch_one(db).await
    }

    pub async fn save(&self, db: &mut PgConnection) -> sqlx::Result<()> {
        sqlx::query(
            "UPDATE backups_backupschedule SET enabled = $1, every = $2, weekday = $3, day = $4, time = $5, keep = $6, prune_now = $7,
                handled_until = $8, next_run_at = $9, utc_offset_minutes = $10, retries = $11, retry_at = $12, last_run_at = $13,
                last_outcome = $14, last_name = $15, last_ok_at = $16 WHERE id = 1",
        )
        .bind(self.enabled)
        .bind(&self.every)
        .bind(self.weekday)
        .bind(self.day)
        .bind(self.time)
        .bind(self.keep)
        .bind(self.prune_now)
        .bind(self.handled_until)
        .bind(self.next_run_at)
        .bind(self.utc_offset_minutes)
        .bind(self.retries)
        .bind(self.retry_at)
        .bind(self.last_run_at)
        .bind(&self.last_outcome)
        .bind(&self.last_name)
        .bind(self.last_ok_at)
        .execute(db)
        .await
        .map(drop)
    }

    /// 管理員可以改的部分。
    fn settings(&self) -> Map<String, Value> {
        let settings = json!({
            "enabled": self.enabled, "every": self.every, "weekday": self.weekday, "day": self.day,
            "time": self.time.format("%H:%M").to_string(), "keep": self.keep,
        });
        settings.as_object().cloned().unwrap_or_default()
    }

    fn payload(&self) -> Value {
        let mut body = self.settings();
        let time = |at: Option<DateTime<Utc>>| json!(at.map(web::time));
        body.insert("next_run_at".into(), time(self.next_run_at.filter(|_| self.enabled)));
        body.insert("utc_offset_minutes".into(), json!(self.utc_offset_minutes));
        body.insert("last_run_at".into(), time(self.last_run_at));
        body.insert("last_outcome".into(), json!(self.last_outcome));
        body.insert("last_name".into(), json!(self.last_name));
        body.insert("retry_at".into(), time(self.retry_at));
        Value::Object(body)
    }
}

pub async fn lock_state(db: &mut PgConnection) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO backups_backupstate (id, used_bytes) VALUES (1, 0) ON CONFLICT DO NOTHING").execute(&mut *db).await?;
    sqlx::query("SELECT id FROM backups_backupstate WHERE id = 1 FOR UPDATE").execute(db).await.map(drop)
}

/// 備份服務最近有沒有回報。
pub async fn worker_online(pool: &PgPool) -> sqlx::Result<bool> {
    let seen: Option<Option<DateTime<Utc>>> =
        sqlx::query_scalar("SELECT worker_seen_at FROM backups_backupstate WHERE id = 1").fetch_optional(pool).await?;
    Ok(is_online(seen.flatten()))
}

// ---- API -----------------------------------------------------------------------------------

async fn overview(app: &App) -> Result<Value, Error> {
    let pool = &app.pool;
    type State = (Option<DateTime<Utc>>, i64, Option<i64>, Option<i64>, Option<DateTime<Utc>>);
    let sql = "SELECT scanned_at, used_bytes, disk_total_bytes, disk_free_bytes, worker_seen_at FROM backups_backupstate WHERE id = 1";
    let state: Option<State> = sqlx::query_as(sql).fetch_optional(pool).await?;
    let (scanned, used, total, free, seen) = state.unwrap_or_default();
    let active = Job::list(pool, "WHERE j.status IN ('queued', 'running') ORDER BY j.created_at LIMIT 1").await?;
    let last = Job::list(pool, "WHERE j.status NOT IN ('queued', 'running') ORDER BY j.finished_at DESC, j.id DESC LIMIT 1").await?;
    let failures =
        Job::list(pool, "WHERE j.kind = 'create' AND j.status = 'failed' ORDER BY j.finished_at DESC, j.id DESC LIMIT 10").await?;
    let mut db = pool.begin().await?;
    let schedule = Schedule::lock(&mut db).await?.payload();
    db.commit().await?;
    // 誰可以接手還原後的網站，憑證的雜湊值不給前端。
    let operation = shared_state::read(app, LAST_OPERATION).map(|mut last| {
        if let Some(last) = last.as_object_mut() {
            last.retain(|key, _| !key.starts_with("pass_") && !key.starts_with("takeover_"));
        }
        last
    });
    Ok(json!({
        "backups": Record::all(pool).await?.iter().map(Record::payload).collect::<Vec<_>>(),
        "job": active.first(), "last_job": last.first(), "failures": failures,
        "state": {
            "scanned_at": scanned.map(web::time), "used_bytes": used, "disk_total_bytes": total, "disk_free_bytes": free,
            "worker_online": is_online(seen),
        },
        "keep": { "full": KEEP[0].1, "pre_restore": KEEP[1].1, "pre_reset": KEEP[2].1 },
        "revision": short(&app.config.revision), "last_operation": operation, "schedule": schedule,
    }))
}

fn conflict(text: &str) -> Error {
    Error::Status(StatusCode::CONFLICT, text.into())
}

/// 一次只能有一件工作，而且備份服務要在執行。
pub async fn queue(app: &App, user: Option<Uuid>, kind: &str, name: &str, options: Value) -> Result<(), Error> {
    if !worker_online(&app.pool).await? {
        return Err(conflict(OFFLINE));
    }
    let mut db = app.pool.begin().await?;
    lock_state(&mut db).await?;
    let busy: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM backups_backupjob WHERE status IN ('queued', 'running'))")
        .fetch_one(&mut *db)
        .await?;
    if busy {
        return Err(conflict("已經有備份、刪除、還原或重設在進行，請等它完成。"));
    }
    add_job(&mut db, user, kind, "admin", "queued", name, options).await?;
    db.commit().await?;
    Ok(())
}

pub async fn add_job(
    db: &mut PgConnection,
    user: Option<Uuid>,
    kind: &str,
    source: &str,
    status: &str,
    name: &str,
    options: Value,
) -> sqlx::Result<i64> {
    sqlx::query_scalar(
        "INSERT INTO backups_backupjob (kind, status, step, source, name, requested_by_id, error, options, created_at, started_at)
         VALUES ($1, $2, 'queued', $3, $4, $5, '', $6, clock_timestamp(), CASE WHEN $2 = 'running' THEN clock_timestamp() END) RETURNING id",
    )
    .bind(kind)
    .bind(status)
    .bind(source)
    .bind(name)
    .bind(user)
    .bind(Json(options))
    .fetch_one(db)
    .await
}

async fn accepted(app: &App) -> Answer {
    Ok(web::reply(StatusCode::ACCEPTED, overview(app).await?))
}

fn check_typed(input: &Input, expected: &str, problem: &str) -> Result<(), Error> {
    if input.raw("confirm").and_then(Value::as_str) == Some(expected) {
        return Ok(());
    }
    Err(Error::Invalid(json!({ "confirm": problem })))
}

pub async fn index(State(app): State<App>, visit: Visit) -> Answer {
    if visit.method == Method::POST {
        queue(&app, Some(visit.member()?.id), "create", "", json!({})).await?;
        return accepted(&app).await;
    }
    web::ok(overview(&app).await?)
}

pub async fn delete(State(app): State<App>, visit: Visit, Path(name): Path<String>, request: Request) -> Answer {
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    let record = Record::find(&app.pool, &name).await?;
    check_typed(&input, &record.name, "請輸入完整的備份名稱。")?;
    queue(&app, Some(user.id), "delete", &record.name, json!({})).await?;
    accepted(&app).await
}

/// 從列表移除一次失敗的備份；磁碟上沒有留下任何東西。
pub async fn dismiss(State(app): State<App>, Path(number): Path<String>) -> Answer {
    let gone = sqlx::query("DELETE FROM backups_backupjob WHERE id = $1 AND kind = 'create' AND status = 'failed'")
        .bind(number.parse::<i64>().unwrap_or(-1))
        .execute(&app.pool)
        .await?;
    if gone.rows_affected() == 0 {
        return Err(Error::Missing("BackupJob"));
    }
    web::ok(overview(&app).await?)
}

pub async fn schedule(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    let mut db = app.pool.begin().await?;
    let mut row = Schedule::lock(&mut db).await?;
    let before = row.settings();
    let mut fields = input.fields();
    row.enabled = fields.flag("enabled", false).unwrap_or(row.enabled);
    row.every = fields.choice("every", &["day", "week", "month"], false, false).unwrap_or(row.every);
    let mut number = |name: &str, range, now: i16| {
        if fields.has(name) { fields.number(name, Some(range), false).map_or(now, |value| value as i16) } else { now }
    };
    row.weekday = number("weekday", (0, 6), row.weekday);
    row.day = number("day", (1, 28), row.day);
    if let Some(value) = fields.given("time", false) {
        match value.as_str().and_then(|value| NaiveTime::parse_from_str(value, "%H:%M").ok()) {
            Some(time) => row.time = time,
            None => fields.fail("time", &["時間格式錯誤，請在下列格式中擇一取代：hh:mm。"]),
        }
    }
    if fields.has("keep") {
        row.keep = fields.number("keep", Some((1, 30)), false).map_or(row.keep, |value| value as i16);
    }
    fields.done()?;
    let changes: Map<String, Value> = row
        .settings()
        .into_iter()
        .filter(|(name, value)| before.get(name) != Some(value))
        .map(|(name, value)| (name.clone(), json!({ "from": before[&name], "to": value })))
        .collect();
    if !changes.is_empty() {
        if changes.contains_key("keep") {
            let extra: Vec<String> = sqlx::query_scalar(
                "SELECT name FROM backups_backuprecord WHERE source = 'schedule' AND imported_at IS NULL
                 ORDER BY right(name, 15) COLLATE \"C\" DESC, id OFFSET $1",
            )
            .bind(i64::from(row.keep))
            .fetch_all(&mut *db)
            .await?;
            if !extra.is_empty() && input.raw("confirm_prune") != Some(&json!(extra)) {
                let detail = format!("會刪除 {} 份較舊的自動備份，請先確認。", extra.len());
                return Ok(web::reply(StatusCode::CONFLICT, json!({ "detail": detail, "prune": extra })));
            }
            row.prune_now = !extra.is_empty();
        }
        if changes.keys().any(|name| name != "keep") {
            // 從現在起算，改設定才不會馬上補做已經過去的時間。
            let now = Utc::now();
            (row.handled_until, row.next_run_at, row.retries, row.retry_at, row.last_ok_at) = (Some(now), None, 0, None, Some(now));
        }
        row.save(&mut db).await?;
        sqlx::query("UPDATE backups_backupschedule SET updated_at = now(), updated_by_id = $1 WHERE id = 1")
            .bind(user.id)
            .execute(&mut *db)
            .await?;
        audit(&mut db, "backup_schedule_updated", user.id, Some(user.id), json!({ "backup_schedule": changes })).await?;
    }
    db.commit().await?;
    web::ok(overview(&app).await?)
}

// ---- 還原與重設 ------------------------------------------------------------------------------

/// 重設之前放不放得下一份備份。
async fn space(app: &App) -> sqlx::Result<Option<(u64, u64)>> {
    let Ok(disk) = rustix::fs::statvfs(&app.config.documents) else { return Ok(None) };
    let database: i64 = sqlx::query_scalar("SELECT pg_database_size(current_database())").fetch_one(&app.pool).await?;
    Ok(Some((disk.f_bavail * disk.f_frsize, LEAST_FREE + database as u64)))
}

pub async fn site(State(app): State<App>, visit: Visit) -> Answer {
    let user: &User = &*visit.member()?;
    let space = space(&app).await?.map(|(free, need)| json!({ "free_bytes": free, "need_bytes": need, "enough": free >= need }));
    web::ok(json!({
        "site_name": Site::current(&app.pool).await?.name, "mfa": user.totp(&app.pool).await?.is_some(), "space": space,
        "worker_online": worker_online(&app.pool).await?,
    }))
}

fn queued() -> Answer {
    Ok(web::reply(StatusCode::ACCEPTED, json!({ "queued": true })))
}

pub async fn restore(State(app): State<App>, visit: Visit, Path(name): Path<String>, request: Request) -> Answer {
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    let record = Record::find(&app.pool, &name).await?;
    check_typed(&input, &record.name, "請輸入完整的備份名稱。")?;
    connections::confirm(&visit, &user, &input.shown("code"), &input.shown("password")).await?;
    queue(&app, Some(user.id), "restore", &record.name, json!({})).await?;
    queued()
}

/// 一次性的憑證，排好工作之後才給瀏覽器。只有雜湊值會跟著工作存進 last-operation.json，因為資料庫就要換掉了。
pub fn ticket(kind: &str, lasts: Duration) -> (String, Map<String, Value>) {
    let token = URL_SAFE_NO_PAD.encode(django::random_bytes::<32>());
    let expires = (Utc::now() + lasts).to_rfc3339_opts(chrono::SecondsFormat::Micros, false);
    let kept = Map::from_iter([(format!("{kind}_hash"), json!(code_hash(&token))), (format!("{kind}_expires"), json!(expires))]);
    (token, kept)
}

pub async fn reset(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    check_typed(&input, &Site::current(&app.pool).await?.name, "請輸入完整的網站名稱。")?;
    let skip = input.raw("skip_backup").is_some_and(|value| match value {
        Value::Null | Value::Bool(false) => false,
        Value::String(text) => !text.is_empty(),
        Value::Number(number) => number.as_f64() != Some(0.0),
        Value::Array(items) => !items.is_empty(),
        Value::Object(items) => !items.is_empty(),
        Value::Bool(true) => true,
    });
    if !skip && space(&app).await?.is_some_and(|(free, need)| free < need) {
        return Err(conflict("磁碟空間不夠先備份；要不備份直接重設，請勾選確認。"));
    }
    connections::confirm(&visit, &user, &input.shown("code"), &input.shown("password")).await?;
    let mut options = Map::from_iter([("skip_backup".to_string(), json!(skip))]);
    let (token, kept) = ticket("pass", Duration::minutes(PASS_MINUTES));
    options.extend(kept);
    queue(&app, Some(user.id), "reset", "", Value::Object(options)).await?;
    visit.set_cookie(PASS_COOKIE, &token, Some(PASS_MINUTES * 60), true);
    queued()
}
