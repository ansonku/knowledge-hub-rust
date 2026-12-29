//! 自己的帳號、成員管理和帳號安全設定。

use axum::extract::State;
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use sqlx::{FromRow, PgConnection, Postgres, QueryBuilder};
use uuid::Uuid;

use crate::{
    App, accounts, connections, django,
    input::{Body, Fields, is_email},
    mail, pages,
    publication::{like, page_number},
    site::Site,
    users::{Role, User, audit, is_username},
    visit::{ERROR, SUCCESS, Visit, WARNING},
    web::{self, Answer, Error, Id, redirect},
};

const MEMBERS: &str = "/app/admin/members/";
/// 只有這個標籤的訊息會顯示在成員管理頁。
const TAG: &str = "members";
const PAGE_SIZE: i64 = 25;
/// 執行 HTML 文件的安全測試是否已經通過。
const HTML_GATE_PASSED: bool = true;

// ---- 自己的帳號 ------------------------------------------------------------------------------

pub async fn me(State(app): State<App>, visit: Visit) -> Answer {
    let user = visit.member()?;
    let left = user.totp(&app.pool).await?.map(|totp| totp.codes_left());
    let mut body = user.payload();
    body["csrf_token"] = json!(visit.csrf_token());
    body["mfa"] = json!({ "enabled": left.is_some(), "recovery_codes": left, "required": user.must_set_up_mfa(&app.pool).await? });
    body["limits"] = Site::current(&app.pool).await?.file_limits(app.config.max_batch);
    web::ok(body)
}

pub async fn update_me(State(app): State<App>, visit: Visit, Body(data): Body) -> Answer {
    let name = match data.get("display_name") {
        Some(Value::String(text)) => text.trim().to_string(),
        None | Some(Value::Null) => String::new(),
        Some(other) => other.to_string(),
    };
    let mut problems = Vec::new();
    let length = name.chars().count();
    if length > 150 {
        problems.push(json!({ "message": format!("請確認這個值至多包含 150 個字 (目前為 {length} 個字)。"), "code": "max_length" }));
    }
    if name.contains('\0') {
        problems.push(json!({ "message": "不允許空（null）字元。", "code": "null_characters_not_allowed" }));
    }
    if !problems.is_empty() {
        return Err(Error::Invalid(json!({ "errors": { "display_name": problems } })));
    }
    let mut user = User::clone(&*visit.member()?);
    let mut tx = app.pool.begin().await?;
    sqlx::query("UPDATE users_user SET display_name = $2, updated_at = now() WHERE id = $1")
        .bind(user.id)
        .bind(&name)
        .execute(&mut *tx)
        .await?;
    audit(&mut tx, "display_name_changed", user.id, Some(user.id), json!({})).await?;
    tx.commit().await?;
    user.display_name = name;
    visit.refresh(user);
    me(State(app), visit).await
}

// ---- 成員清單 -------------------------------------------------------------------------------

fn managed(user: &User) -> Value {
    let mut body = user.payload();
    body["is_active"] = json!(user.is_active);
    body["pending_activation"] = json!(user.pending_activation);
    body["last_login"] = json!(user.last_login.map(web::time));
    body["date_joined"] = json!(web::time(user.date_joined));
    body
}

fn add_context(visit: &Visit, body: &mut Value) {
    body["csrf_token"] = json!(visit.csrf_token());
    body["roles"] = Role::ALL.iter().map(|role| json!([role.name(), role.label()])).collect();
    body["notices"] = visit
        .messages()
        .iter()
        .filter(|message| message.tag.split_whitespace().any(|tag| tag == TAG))
        .map(|message| json!({ "text": message.text, "warning": message.level >= WARNING }))
        .collect();
}

pub async fn list(State(app): State<App>, visit: Visit) -> Answer {
    let query = visit.query();
    let words: String = query.text("q").replace('\0', "").trim().chars().take(150).collect();
    let filter = |sql: &mut QueryBuilder<Postgres>| {
        sql.push(" FROM users_user WHERE true");
        if !words.is_empty() {
            for (at, column) in ["username", "email", "display_name"].iter().enumerate() {
                sql.push(if at == 0 { " AND (" } else { " OR " })
                    .push(format!("upper({column}) LIKE upper("))
                    .push_bind(like(&words))
                    .push(")");
            }
            sql.push(")");
        }
        if let Some(role) = query.get("role").and_then(Role::of) {
            sql.push(" AND role = ").push_bind(role.name());
        }
        sql.push(match query.get("status") {
            Some("active") => " AND is_active AND NOT pending_activation",
            Some("pending") => " AND pending_activation",
            Some("disabled") => " AND NOT is_active AND NOT pending_activation",
            _ => "",
        });
    };
    let mut sql = QueryBuilder::new("SELECT count(*)");
    filter(&mut sql);
    let count: i64 = sql.build_query_scalar().fetch_one(&app.pool).await?;
    let pages = ((count + PAGE_SIZE - 1) / PAGE_SIZE).max(1);
    let page = page_number(query.get("page"), pages);
    let mut sql = QueryBuilder::new("SELECT *");
    filter(&mut sql);
    sql.push(" ORDER BY username LIMIT ").push_bind(PAGE_SIZE).push(" OFFSET ").push_bind((page - 1) * PAGE_SIZE);
    let users: Vec<User> = sql.build_query_as().fetch_all(&app.pool).await?;
    let mut body = json!({ "count": count, "page": page, "page_count": pages, "results": users.iter().map(managed).collect::<Vec<_>>() });
    add_context(&visit, &mut body);
    web::ok(body)
}

#[derive(FromRow)]
struct Event {
    id: i64,
    action: String,
    created_at: DateTime<Utc>,
    actor: Option<String>,
    metadata: Value,
}

pub async fn detail(State(app): State<App>, visit: Visit, Id(id): Id) -> Answer {
    let user = User::find(&app.pool, id).await?.ok_or(Error::Missing("User"))?;
    let (mfa, google): (bool, bool) = sqlx::query_as(
        "SELECT EXISTS (SELECT 1 FROM mfa_authenticator WHERE user_id = $1),
                EXISTS (SELECT 1 FROM socialaccount_socialaccount WHERE user_id = $1 AND provider = 'google')",
    )
    .bind(id)
    .fetch_one(&app.pool)
    .await?;
    let events: Vec<Event> = sqlx::query_as(
        "SELECT a.id, a.action, a.created_at, a.metadata, u.username AS actor
         FROM users_auditlog a LEFT JOIN users_user u ON u.id = a.actor_id WHERE a.target_id = $1 ORDER BY a.created_at DESC LIMIT 25",
    )
    .bind(id)
    .fetch_all(&app.pool)
    .await?;
    let mut account = managed(&user);
    account["mfa_enabled"] = json!(mfa);
    account["google_linked"] = json!(google);
    account["is_self"] = json!(visit.member()?.id == id);
    let audit: Vec<Value> = events
        .iter()
        .map(|event| {
            json!({
                "id": event.id, "action": event.action, "created_at": web::time(event.created_at), "actor": event.actor,
                "reason": event.metadata.get("reason"),
            })
        })
        .collect();
    let mut body = json!({ "account": account, "actions": ACTIONS, "audit": audit });
    add_context(&visit, &mut body);
    web::ok(body)
}

// ---- 邀請與管理（表單）-------------------------------------------------------------------------

const ACTIONS: [(&str, &str); 6] = [
    ("role", "變更角色"),
    ("disable", "停用帳號"),
    ("enable", "重新啟用帳號"),
    ("resend", "重寄啟用信"),
    ("password", "寄送密碼重設信"),
    ("mfa", "重設雙因素驗證"),
];

/// 資料庫確定寫入之後才寄出的信。
struct Letter {
    to: String,
    subject: &'static str,
    body: String,
}

async fn deliver(visit: &Visit, letter: Option<Letter>) {
    if let Some(letter) = letter
        && !mail::send(visit, &letter.to, letter.subject, &letter.body).await
    {
        visit.tell(WARNING, "郵件寄送失敗，請確認郵件設定後重試。", TAG);
    }
}

/// 可以使用管理功能的管理員。
async fn require_admin(visit: &Visit) -> Result<(), Error> {
    let user = accounts::required(visit)?;
    if user.role != Role::Admin {
        return Err(accounts::forbidden_page().into());
    }
    if user.must_set_up_mfa(&visit.app.pool).await? {
        let next: String = form_urlencoded::byte_serialize(visit.full_path().as_bytes()).collect();
        return Err(redirect(&format!("/accounts/2fa/totp/activate/?next={}", next.replace("%2F", "/"))).into());
    }
    if visit.is_post() {
        accounts::require_recent(visit).await?;
    }
    Ok(())
}

/// 固定用同樣的順序鎖住所有管理員，同時停用彼此時才不會一個都不剩。回傳使用中的人數。
async fn lock_admins(visit: &Visit, db: &mut PgConnection) -> Result<usize, Error> {
    let own = visit.member()?;
    let secret = &visit.app.config.secret_key;
    let admins: Vec<User> = sqlx::query_as("SELECT * FROM users_user WHERE role = 'admin' ORDER BY id FOR UPDATE").fetch_all(db).await?;
    let valid = admins.iter().any(|admin| admin.id == own.id && admin.is_active && admin.session_hash(secret) == own.session_hash(secret));
    if !valid {
        return Err(accounts::forbidden_page().into());
    }
    Ok(admins.iter().filter(|admin| admin.is_active).count())
}

async fn new_activation(visit: &Visit, db: &mut PgConnection, user: &User) -> sqlx::Result<Letter> {
    let nonce = Uuid::new_v4();
    sqlx::query("UPDATE users_user SET activation_nonce = $2, updated_at = now() WHERE id = $1")
        .bind(user.id)
        .bind(nonce)
        .execute(db)
        .await?;
    let link = format!("{}/accounts/activate/{}/{}/", visit.app.config.public_origin, user.id, accounts::activation_token(visit, nonce));
    Ok(Letter {
        to: user.email.clone(), subject: "Knowledge Hub 帳號啟用", body: format!("請在 24 小時內設定密碼：\n{link}")
    })
}

fn too_long(value: &str, most: usize) -> Option<String> {
    let length = value.chars().count();
    (length > most).then(|| format!("請確認這個值至多包含 {most} 個字 (目前為 {length} 個字)。"))
}

fn not_an_option(value: &str) -> String {
    format!("請選擇有效的選項, {value} 不是一個可用的選項。")
}

fn flash(visit: &Visit, problems: Vec<String>) {
    problems.into_iter().for_each(|problem| visit.tell(ERROR, problem, TAG));
}

pub async fn manage(visit: Visit) -> Answer {
    require_admin(&visit).await?;
    if visit.is_post() { invite(&visit).await } else { Ok(redirect(MEMBERS)) }
}

pub async fn invite(visit: &Visit) -> Answer {
    require_admin(visit).await?;
    let form = visit.form();
    let username: String = unicode_normalization::UnicodeNormalization::nfkc(form.text("username").trim()).collect();
    let (email, name, role) = (form.text("email").trim().to_lowercase(), form.text("display_name").trim(), form.text("role"));
    let (name_taken, email_taken) = User::taken(&visit.app.pool, &username.replace('\0', ""), &email.replace('\0', "")).await?;
    let required = || accounts::REQUIRED.to_string();
    let null = |value: &str| value.contains('\0').then(|| "不允許空（null）字元。".to_string());

    // 帳號名稱的格式和重複由模型檢查，Django 會把它排在最後。
    let mut problems: Vec<String> = Vec::new();
    let username_problems: Vec<String> =
        if username.is_empty() { vec![required()] } else { too_long(&username, 150).into_iter().chain(null(&username)).collect() };
    let username_ok = username_problems.is_empty();
    problems.extend(username_problems);
    if email.is_empty() {
        problems.push(required());
    } else if !is_email(&email) || email.contains('\0') {
        problems.push("請輸入有效的電子郵件地址。".into());
    } else if let Some(problem) = too_long(&email, 254) {
        problems.push(problem);
    } else if email_taken {
        problems.push("此電子郵件已被使用。".into());
    }
    problems.extend(too_long(name, 150).into_iter().chain(null(name)));
    let wanted = Role::of(role);
    if role.is_empty() {
        problems.push(required());
    } else if wanted.is_none() {
        problems.push(not_an_option(role));
    }
    if username_ok && !is_username(&username) {
        problems.push("輸入合法的使用者名稱。只能包含字母、數字和 @/./+/-/_ 符號。".into());
    } else if username_ok && name_taken {
        problems.push("一個相同名稱的使用者已經存在。".into());
    }
    let Some(role) = wanted.filter(|_| problems.is_empty()) else {
        flash(visit, problems);
        return Ok(redirect(MEMBERS));
    };

    let mut user = User::new(username, email, name.to_string(), role, django::unusable_password());
    user.is_active = false;
    user.pending_activation = true;
    let actor = visit.member()?.id;
    let mut tx = visit.app.pool.begin().await?;
    lock_admins(visit, &mut tx).await?;
    if let Err(error) = user.insert(&mut tx).await {
        if error.as_database_error().is_some_and(|error| error.is_unique_violation()) {
            flash(visit, vec!["帳號名稱或電子郵件已被使用。".into()]);
            return Ok(redirect(MEMBERS));
        }
        return Err(error.into());
    }
    let letter = new_activation(visit, &mut tx, &user).await?;
    audit(&mut tx, "invited", user.id, Some(actor), json!({ "role": role.name() })).await?;
    tx.commit().await?;
    deliver(visit, Some(letter)).await;
    visit.tell(SUCCESS, format!("已建立待啟用帳號 {}，並寄出啟用信。", user.username), TAG);
    Ok(redirect(MEMBERS))
}

pub async fn manage_one(visit: Visit, Id(id): Id) -> Answer {
    require_admin(&visit).await?;
    if User::find(&visit.app.pool, id).await?.is_none() {
        return pages::missing(&visit).await;
    }
    if visit.is_post() { change(&visit, id).await } else { Ok(redirect(&format!("{MEMBERS}{id}/"))) }
}

pub async fn change(visit: &Visit, id: Uuid) -> Answer {
    require_admin(visit).await?;
    let back = format!("{MEMBERS}{id}/");
    let form = visit.form();
    let (action, role, reason) = (form.text("action"), form.text("role"), form.text("reason").trim());
    let verified = form.get("verified").is_some_and(|value| !matches!(value, "" | "false" | "False"));
    let mut problems: Vec<String> = Vec::new();
    let known = ACTIONS.iter().any(|(name, _)| *name == action);
    if action.is_empty() {
        problems.push(accounts::REQUIRED.into());
    } else if !known {
        problems.push(not_an_option(action));
    }
    let role_problem = !role.is_empty() && Role::of(role).is_none();
    if role_problem {
        problems.push(not_an_option(role));
    }
    let reason_problems: Vec<String> =
        too_long(reason, 500).into_iter().chain(reason.contains('\0').then(|| "不允許空（null）字元。".to_string())).collect();
    let has_reason = !reason.is_empty() && reason_problems.is_empty();
    problems.extend(reason_problems);
    if action == "role" && Role::of(role).is_none() {
        problems.push("請選擇新角色。".into());
    }
    if action == "mfa" && !(has_reason && verified) {
        problems.push("重設雙因素驗證需要填寫理由並確認已完成身分核對。".into());
    }
    if problems.is_empty() {
        let mut tx = visit.app.pool.begin().await?;
        let active = lock_admins(visit, &mut tx).await?;
        let Some(user) = User::lock(&mut tx, id).await? else { return pages::missing(visit).await };
        match apply(visit, &mut tx, user, active, action, Role::of(role), reason).await? {
            Ok(letter) => {
                tx.commit().await?;
                deliver(visit, letter).await;
                visit.tell(SUCCESS, "已完成帳號操作。", TAG);
                return Ok(redirect(&back));
            }
            Err(problem) => problems.push(problem.into()),
        }
    }
    flash(visit, problems);
    Ok(redirect(&back))
}

/// 執行一項操作；內層的 `Err` 是不能執行的原因。
async fn apply(
    visit: &Visit,
    db: &mut PgConnection,
    mut user: User,
    active: usize,
    action: &str,
    role: Option<Role>,
    reason: &str,
) -> Result<Result<Option<Letter>, &'static str>, Error> {
    let actor = visit.member()?.id;
    if user.id == actor && matches!(action, "disable" | "role" | "mfa") {
        return Ok(Err("這項操作需要由另一位管理員執行。"));
    }
    let last = user.is_active && user.role == Role::Admin && active == 1;
    if last && (action == "disable" || (action == "role" && role != Some(Role::Admin))) {
        return Ok(Err("必須保留至少一位使用中的管理員。"));
    }
    let letter = |subject, body: String| Some(Letter { to: user.email.clone(), subject, body });
    Ok(Ok(match (action, role) {
        ("role", Some(role)) => {
            sqlx::query("UPDATE users_user SET role = $2, updated_at = now() WHERE id = $1")
                .bind(user.id)
                .bind(role.name())
                .execute(&mut *db)
                .await?;
            connections::stop_for_former_admin(db, user.id).await?;
            audit(db, "role_changed", user.id, Some(actor), json!({ "old_role": user.role.name(), "role": role.name() })).await?;
            letter("Knowledge Hub 角色變更", format!("你的角色已變更為 {}。", role.label()))
        }
        ("disable" | "enable", _) => {
            if user.pending_activation {
                return Ok(Err("請先完成帳號啟用。"));
            }
            let enable = action == "enable";
            sqlx::query("UPDATE users_user SET is_active = $2 WHERE id = $1").bind(user.id).bind(enable).execute(&mut *db).await?;
            user.revoke_sessions(db).await?;
            connections::stop_for_former_admin(db, user.id).await?;
            audit(db, if enable { "enabled" } else { "disabled" }, user.id, Some(actor), json!({})).await?;
            let text = if enable { "你的帳號已重新啟用。" } else { "你的帳號已停用。" };
            Some(Letter { to: user.email, subject: "Knowledge Hub 帳號狀態", body: text.into() })
        }
        ("resend", _) => {
            if !user.pending_activation || user.is_active {
                return Ok(Err("此帳號目前沒有待處理的邀請。"));
            }
            let letter = new_activation(visit, db, &user).await?;
            audit(db, "activation_resent", user.id, Some(actor), json!({})).await?;
            Some(letter)
        }
        ("password", _) => {
            if !user.is_active {
                return Ok(Err("只有使用中的帳號可以重設密碼。"));
            }
            audit(db, "password_reset_requested", user.id, Some(actor), json!({})).await?;
            letter("Knowledge Hub 密碼重設", format!("請在一小時內重設密碼：\n{}", accounts::reset_link(visit, &user)))
        }
        ("mfa", _) => {
            let gone = sqlx::query("DELETE FROM mfa_authenticator WHERE user_id = $1").bind(user.id).execute(&mut *db).await?;
            if gone.rows_affected() == 0 {
                return Ok(Err("此帳號尚未啟用雙因素驗證。"));
            }
            user.revoke_sessions(db).await?;
            audit(db, "mfa_admin_reset", user.id, Some(actor), json!({ "reason": reason, "identity_verified": true })).await?;
            Some(Letter {
                to: user.email,
                subject: "Knowledge Hub 雙因素驗證重設",
                body: "管理員已重設雙因素驗證。請重新登入並設定驗證器。".into(),
            })
        }
        _ => return Err(Error::Broken("沒有這項帳號操作")),
    }))
}

// ---- 帳號安全設定 ----------------------------------------------------------------------------

pub async fn security(State(app): State<App>) -> Answer {
    let site = Site::current(&app.pool).await?;
    let (admins, without): (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE NOT EXISTS (SELECT 1 FROM mfa_authenticator m WHERE m.user_id = u.id AND m.type = 'totp'))
         FROM users_user u WHERE role = 'admin' AND is_active",
    )
    .fetch_one(&app.pool)
    .await?;
    let mut body = json!({
        "require_admin_mfa": site.require_admin_mfa, "admins": admins, "admins_without_mfa": without, "html_run_available": HTML_GATE_PASSED,
    });
    if HTML_GATE_PASSED {
        body["html_run_enabled"] = json!(site.html_run_enabled);
    }
    web::ok(body)
}

pub async fn update_security(State(app): State<App>, visit: Visit, Body(data): Body) -> Answer {
    let mut fields = Fields::of(&data);
    let mfa = fields.flag("require_admin_mfa", false);
    let run = fields.flag("html_run_enabled", false);
    fields.done()?;
    let user = visit.member()?;
    if mfa.is_none() && run.is_none() {
        return Err(Error::Invalid(json!({ "detail": "沒有要變更的設定。" })));
    }
    if mfa == Some(true) && user.totp(&app.pool).await?.is_none() {
        return Err(Error::Invalid(json!({ "require_admin_mfa": "請先為自己的帳號開啟雙因素驗證，再要求所有管理員開啟。" })));
    }
    if run.is_some() && !HTML_GATE_PASSED {
        return Err(Error::Invalid(json!({ "html_run_enabled": "執行 HTML 的安全測試尚未通過，目前無法開啟。" })));
    }
    let mut tx = app.pool.begin().await?;
    let site = Site::lock(&mut tx).await?;
    let mut changes = Map::new();
    for (name, from, to) in [("require_admin_mfa", site.require_admin_mfa, mfa), ("html_run_enabled", site.html_run_enabled, run)] {
        if let Some(to) = to.filter(|&to| to != from) {
            changes.insert(name.into(), json!({ "from": from, "to": to }));
        }
    }
    if !changes.is_empty() {
        audit(&mut tx, "site_security_updated", user.id, Some(user.id), Value::Object(changes)).await?;
        sqlx::query("UPDATE documents_sitesettings SET require_admin_mfa = $1, html_run_enabled = $2, updated_by_id = $3, updated_at = now() WHERE id = 1")
            .bind(mfa.unwrap_or(site.require_admin_mfa))
            .bind(run.unwrap_or(site.html_run_enabled))
            .bind(user.id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    security(State(app)).await
}
