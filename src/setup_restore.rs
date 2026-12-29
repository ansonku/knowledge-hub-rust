//! 首次設定時還原備份，再接手備份裡的一位管理員。對應 backups/setup_restore.py。
//!
//! 還原到一半會換掉資料庫，登入狀態也跟著不見，所以分成兩個證明：還原之前要設定碼（或剛才重設網站的人拿到的憑證），
//! 還原之後要還原時發給這個瀏覽器的憑證。憑證只能用一次。

use axum::{
    extract::{Request, State},
    http::{Method, StatusCode},
};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::{
    App, accounts,
    backups::{self, PASS_COOKIE, Record},
    django,
    input::{Input, Text},
    messaging::code_hash,
    passwords, setup,
    shared_state::{self, LAST_OPERATION},
    users::{User, audit},
    visit::Visit,
    web::{self, Answer, Error},
};

const PERMIT: &str = "setup_restore_permit_until";
const PERMIT_MINUTES: i64 = 30;
const TAKEOVER_COOKIE: &str = "hub_takeover";
const TAKEOVER_HOURS: i64 = 2;

/// 用過的憑證記在快取的表，備份不包含這個表。
fn used_key(kind: &str, hash: &str) -> String {
    format!("rust:setup-{kind}-used:{hash}")
}

async fn mark_used(db: &mut PgConnection, kind: &str, hash: &str) -> sqlx::Result<()> {
    let sql =
        "INSERT INTO hub_security_cache (cache_key, value, expires) VALUES ($1, '', now() + interval '7 days') ON CONFLICT DO NOTHING";
    sqlx::query(sql).bind(used_key(kind, hash)).execute(db).await.map(drop)
}

/// 憑證屬於最近一次操作，還沒過期也還沒用過時，回傳那次操作的結果。
async fn matching(app: &App, visit: &Visit, cookie: &str, kind: &str, operation: &str) -> sqlx::Result<Option<Value>> {
    let (Some(token), Some(last)) = (visit.cookie(cookie).filter(|token| !token.is_empty()), shared_state::read(app, LAST_OPERATION))
    else {
        return Ok(None);
    };
    let hash = code_hash(token);
    let expires = last[format!("{kind}_expires")].as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok());
    if last["operation"] != operation || last[format!("{kind}_hash")] != hash || expires.is_none_or(|at| at < Utc::now()) {
        return Ok(None);
    }
    let used: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM hub_security_cache WHERE cache_key = $1)")
        .bind(used_key(kind, &hash))
        .fetch_one(&app.pool)
        .await?;
    Ok((!used).then_some(last))
}

/// 這個瀏覽器剛重設了網站。
async fn has_pass(app: &App, visit: &Visit) -> sqlx::Result<bool> {
    Ok(matching(app, visit, PASS_COOKIE, "pass", "reset").await?.is_some_and(|last| last["status"] == "done"))
}

fn permitted(visit: &Visit) -> bool {
    visit.get(PERMIT).and_then(|until| until.as_f64()).is_some_and(|until| accounts::unix_time() < until)
}

/// 首次設定的狀態裡，關於還原的部分。
pub async fn status(app: &App, visit: &Visit) -> sqlx::Result<Value> {
    let backups: i64 = sqlx::query_scalar("SELECT count(*) FROM backups_backuprecord").fetch_one(&app.pool).await?;
    let last = shared_state::read(app, LAST_OPERATION).unwrap_or_default();
    let is_reset = last["operation"] == "reset" && last["status"] == "done";
    Ok(json!({
        "backups": backups, "worker_online": backups::worker_online(&app.pool).await?, "permitted": permitted(visit),
        "pass": has_pass(app, visit).await?, "reset_at": if is_reset { last["finished_at"].clone() } else { Value::Null },
    }))
}

fn denied<T>(body: Value) -> Result<T, Error> {
    Err(web::reply(StatusCode::FORBIDDEN, body).into())
}

async fn require_pending(app: &App) -> Result<(), Error> {
    if setup::pending(app).await { Ok(()) } else { denied(json!({ "detail": "首次設定已經完成。", "setup_done": "True" })) }
}

async fn require_permit(app: &App, visit: &Visit) -> Result<(), Error> {
    require_pending(app).await?;
    if permitted(visit) {
        Ok(())
    } else {
        denied(json!({ "detail": "還原許可已過期，請重新輸入設定碼。", "permit_expired": "True" }))
    }
}

/// 設定碼一定要，開放的那一小時內也一樣，因為還原會帶回所有的帳號和文件。
pub async fn verify(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    require_pending(&app).await?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let code = fields.text("code", Text { most: 40, ..Text::optional() });
    fields.done()?;
    let code = code.unwrap_or_default();
    if code.is_empty() && has_pass(&app, &visit).await? {
        let hash = code_hash(visit.cookie(PASS_COOKIE).unwrap_or(""));
        mark_used(&mut *app.pool.acquire().await?, "pass", &hash).await?;
    } else {
        setup::check_code(&app, &visit, &code).await?;
    }
    visit.put(PERMIT, json!(accounts::unix_time() + (PERMIT_MINUTES * 60) as f64));
    web::ok(json!({ "permitted": true }))
}

pub async fn list(State(app): State<App>, visit: Visit) -> Answer {
    require_permit(&app, &visit).await?;
    let mut records = Record::all(&app.pool).await?;
    // 剛才重設時自動做的備份放最前面。
    records.sort_by_key(|record| record.kind != "pre-reset");
    let row = |record: &Record| {
        json!({
            "name": record.name, "kind": record.kind, "source": record.source, "created_at": web::time(record.created_at),
            "revision": backups::short(&record.revision), "file_count": record.file_count, "file_bytes": record.file_bytes,
            "imported": record.imported(), "counts": record.counts(),
        })
    };
    web::ok(json!({
        "backups": records.iter().map(row).collect::<Vec<_>>(), "worker_online": backups::worker_online(&app.pool).await?,
        "revision": backups::short(&app.config.revision),
    }))
}

pub async fn start(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    require_permit(&app, &visit).await?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let name = fields.text("name", Text { most: 64, ..Text::required() });
    fields.done()?;
    let name = name.unwrap_or_default();
    if !Record::all(&app.pool).await?.iter().any(|record| record.name == name) {
        return Err(Error::Invalid(json!({ "name": "找不到這份備份。" })));
    }
    let (token, mut options) = backups::ticket("takeover", Duration::hours(TAKEOVER_HOURS));
    options.insert("actor".into(), json!("首次設定精靈"));
    backups::queue(&app, None, "restore", &name, Value::Object(options)).await?;
    visit.set_cookie(TAKEOVER_COOKIE, &token, Some(TAKEOVER_HOURS * 3600), true);
    Ok(web::reply(StatusCode::ACCEPTED, json!({ "queued": true })))
}

// ---- 還原之後 --------------------------------------------------------------------------------

type Admin = (Uuid, String, String, bool, Option<DateTime<Utc>>);

async fn admins(app: &App) -> sqlx::Result<Vec<Value>> {
    let rows: Vec<Admin> = sqlx::query_as(
        "SELECT u.id, coalesce(nullif(u.display_name, ''), u.username), u.username,
            EXISTS (SELECT 1 FROM mfa_authenticator a WHERE a.user_id = u.id), u.last_login
         FROM users_user u WHERE u.role = 'admin' AND u.is_active ORDER BY u.last_login DESC, u.username",
    )
    .fetch_all(&app.pool)
    .await?;
    let row = |(id, name, username, mfa, last): Admin| json!({ "id": id, "display_name": name, "username": username, "mfa": mfa, "last_login": last.map(web::time) });
    Ok(rows.into_iter().map(row).collect())
}

pub async fn takeover(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    let Some(last) = matching(&app, &visit, TAKEOVER_COOKIE, "takeover", "restore").await? else {
        return denied(json!({ "detail": "沒有可以接手的還原，或接手的時限已過。", "takeover": "False" }));
    };
    if last["status"] != "done" {
        return web::ok(json!({ "failed": true, "error": last["error"].as_str().unwrap_or(""), "undone": last["undone"] }));
    }
    if visit.method == Method::GET {
        return web::ok(json!({
            "admins": admins(&app).await?, "backup": last["backup"], "finished_at": last["finished_at"],
            "mfa_cleared": last["mfa_cleared"] == true, "missing": last["missing"].as_i64().unwrap_or(0),
        }));
    }
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let id = fields.id("user", true);
    let password = fields.text("password", Text { most: 4096, trim: false, ..Text::required() });
    let reset_mfa = fields.flag("reset_mfa", false).unwrap_or(false);
    fields.done()?;
    let (id, password) = (id.unwrap_or_default(), password.unwrap_or_default());
    let mut db = app.pool.begin().await?;
    let Some(mut user) = User::lock(&mut db, id).await?.filter(|user| user.is_active && user.role == crate::users::Role::Admin) else {
        return Err(Error::Invalid(json!({ "user": "請選擇備份裡的一位管理員。" })));
    };
    let weak = passwords::problems(&password, &user.person());
    if !weak.is_empty() {
        return Err(Error::Invalid(json!({ "password": weak })));
    }
    user.set_password(&mut db, django::hash_password(&password).await).await?;
    if reset_mfa {
        sqlx::query("DELETE FROM mfa_authenticator WHERE user_id = $1").bind(user.id).execute(&mut *db).await?;
    }
    mark_used(&mut db, "takeover", last["takeover_hash"].as_str().unwrap_or("")).await?;
    let details = json!({ "backup": last["backup"], "reset_mfa": reset_mfa });
    audit(&mut db, "setup_takeover", user.id, Some(user.id), details).await?;
    db.commit().await?;
    visit.drop_cookie(TAKEOVER_COOKIE);
    web::ok(json!({ "done": true, "next": "/accounts/login/?next=/app/admin/maintenance/" }))
}
