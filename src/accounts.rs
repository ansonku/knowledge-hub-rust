//! 登入、登出、密碼和啟用帳號的網頁。

use axum::{
    extract::Path,
    http::{HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Response},
};
use chrono::Utc;
use minijinja::context;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    django::{self, Signer},
    google,
    input::is_email,
    mail, members, mfa, notices,
    pages::{self, Field, error_list, html},
    passwords,
    users::{User, audit_self},
    visit::{SUCCESS, Visit},
    web::{Answer, Error, Id, Query, redirect},
};

pub const REQUIRED: &str = "此為必需欄位。";
pub const TOO_MANY: &str = "登入嘗試失敗次數過多，請稍後再試。";
const HOME: &str = "/app/";
const LOGIN: &str = "/accounts/login/";
const LOGIN_MINUTES: f64 = 15.0;
const RECENT_SECONDS: f64 = 300.0;
const FORGOT: &str = "<a href=\"/accounts/password/reset/\">忘記您的密碼？</a>";
const EMAIL_LOOK: &str = "autocomplete=\"email\" placeholder=\"電子郵件地址\" maxlength=\"320\"";

// session 裡的名稱，和 allauth 相同。
const RECORDS: &str = "account_authentication_methods";
const RECORDS_USER: &str = "account_authentication_methods_user";
const PENDING: &str = "account_login";
const SUSPENDED: &str = "account_reauthentication_state";
pub const LOGIN_HASH: &str = "hub_primary_login_hash";
const RESET_KEY: &str = "_password_reset_key";
const ACTIVATION: &str = "hub_activation";

pub fn unix_time() -> f64 {
    Utc::now().timestamp_micros() as f64 / 1e6
}

pub fn too_many_page() -> Response {
    let page = "<html>\n    <head><title>Too Many Requests</title></head>\n    <body>\n        <h1>429 Too Many Requests</h1>\n        <p>You have sent too many requests. Please try again later.</p>\n    </body>\n</html>";
    (StatusCode::TOO_MANY_REQUESTS, Html(page)).into_response()
}

pub fn forbidden_page() -> Response {
    (StatusCode::FORBIDDEN, Html("<!doctype html><title>403 Forbidden</title><h1>403 Forbidden</h1>")).into_response()
}

// ---- 轉址 ----------------------------------------------------------------------------------

/// 只能轉到本站，避免被拿來騙人到其他網站。
fn is_safe(visit: &Visit, url: &str) -> bool {
    let host = visit.headers.get(header::HOST).and_then(|value| value.to_str().ok()).unwrap_or("");
    let config = &visit.app.config;
    // 瀏覽器會忽略網址裡的 tab 和換行，並把 \ 當成 /。
    let plain: String = url.trim().chars().filter(|c| !matches!(c, '\t' | '\n' | '\r')).collect();
    let check = |url: &str| {
        if url.is_empty() || url.starts_with("///") || url.starts_with(char::is_control) {
            return false;
        }
        let scheme = url.split_once(':').map(|(scheme, _)| scheme).filter(|scheme| {
            scheme.starts_with(|c: char| c.is_ascii_alphabetic()) && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
        });
        let rest = scheme.map_or(url, |scheme| &url[scheme.len() + 1..]);
        let Some(rest) = rest.strip_prefix("//") else { return scheme.is_none() };
        let site = rest.split(['/', '?', '#']).next().unwrap_or("");
        let known = site == host
            || config.public_origin.ends_with(&format!("//{site}"))
            || (!config.allowed_hosts.iter().any(|h| h == "*") && config.allows_name(site));
        !site.is_empty() && known && scheme.is_none_or(|scheme| matches!(scheme.to_lowercase().as_str(), "http" | "https"))
    };
    check(&plain) && check(&plain.replace('\\', "/"))
}

pub fn next(visit: &Visit) -> Option<String> {
    pages::param(visit, "next").filter(|url| is_safe(visit, url))
}

fn encoded(url: &str) -> String {
    form_urlencoded::byte_serialize(url.as_bytes()).collect()
}

fn with_next(visit: &Visit, url: &str) -> String {
    next(visit).map_or(url.to_string(), |next| format!("{url}?next={}", encoded(&next)))
}

/// 已登入的帳號；沒有登入就轉到登入頁。
pub fn required(visit: &Visit) -> Result<std::sync::Arc<User>, Error> {
    visit.user().ok_or_else(|| redirect(&format!("{LOGIN}?next={}", encoded(&visit.full_path()).replace("%2F", "/"))).into())
}

// ---- 驗證過的方式 -----------------------------------------------------------------------------

fn records(visit: &Visit, user: Uuid) -> Vec<Value> {
    if visit.get(RECORDS_USER) != Some(json!(user)) {
        return Vec::new();
    }
    visit.get(RECORDS).and_then(|records| records.as_array().cloned()).unwrap_or_default()
}

/// 記下這個 session 用什麼方式驗證過。
pub fn record(visit: &Visit, user: Uuid, method: &str, details: &[(&str, Value)]) {
    let mut entry = json!({ "method": method, "at": unix_time() });
    for (name, value) in details {
        entry[*name] = value.clone();
    }
    let mut records = records(visit, user);
    records.push(entry);
    visit.put(RECORDS, Value::Array(records));
    visit.put(RECORDS_USER, json!(user));
}

pub fn clear_records(visit: &Visit) {
    visit.take(RECORDS);
    visit.take(RECORDS_USER);
}

fn clear_login(visit: &Visit) {
    visit.take(PENDING);
    clear_records(visit);
}

/// 再次確認身分的頁面：有開雙因素驗證就只能用驗證碼。
pub async fn confirm_page(visit: &Visit, user: &User) -> Result<&'static str, Error> {
    if user.totp(&visit.app.pool).await?.is_some() {
        Ok("/accounts/2fa/reauthenticate/")
    } else if django::usable(&user.password) {
        Ok("/accounts/reauthenticate/")
    } else {
        Err(forbidden_page().into())
    }
}

/// 五分鐘內沒有再確認過身分，就先去確認；表單的內容會留著，確認後接著執行。
pub async fn require_recent(visit: &Visit) -> Result<(), Error> {
    let Some(user) = visit.user() else { return Err(suspend(visit, LOGIN).into()) };
    let page = confirm_page(visit, &user).await?;
    let latest = records(visit, user.id)
        .into_iter()
        .rfind(|record| record["reauthenticated"] == true && matches!(record["method"].as_str(), Some("password" | "mfa")));
    match latest.and_then(|record| record["at"].as_f64()) {
        Some(at) if unix_time() - at < RECENT_SECONDS => Ok(()),
        _ => Err(suspend(visit, page).into()),
    }
}

/// 剛才確認身分用的是目前該用的方式：有雙因素驗證就要用驗證碼。
pub async fn confirmed_with_current_factor(visit: &Visit, user: &User) -> sqlx::Result<bool> {
    let factor = if user.totp(&visit.app.pool).await?.is_some() { "mfa" } else { "password" };
    let latest = records(visit, user.id).pop().unwrap_or_default();
    let is_recent = latest["at"].as_f64().is_some_and(|at| unix_time() - at < RECENT_SECONDS);
    Ok(is_recent && latest["reauthenticated"] == true && latest["method"] == factor)
}

fn suspend(visit: &Visit, page: &str) -> Response {
    if visit.is_post() {
        let request = json!({
            "path": visit.path, "path_info": visit.path, "META": { "REQUEST_METHOD": "POST", "REMOTE_ADDR": visit.address },
            "GET": visit.raw_query(), "POST": visit.form().encoded(), "method": "POST", "scheme": "http",
        });
        visit.put(SUSPENDED, json!({ "request": request.to_string() }));
    }
    redirect(&format!("{page}?next={}", encoded(&visit.full_path())))
}

/// 確認身分之後，回到原本要做的事。
async fn resume(visit: &Visit) -> Answer {
    let suspended = visit.take(SUSPENDED);
    let Some(url) = next(visit) else { return Ok(redirect(HOME)) };
    let request = suspended.and_then(|state| serde_json::from_str::<Value>(state["request"].as_str()?).ok());
    if let Some(request) = request.filter(|request| request["path"] == url.as_str() && request["method"] == "POST") {
        visit.replace_form(Query::of(request["POST"].as_str()));
        let member = url.strip_prefix("/accounts/manage/").and_then(|rest| Uuid::parse_str(rest.strip_suffix('/')?).ok());
        return match (url.as_str(), member) {
            ("/accounts/manage/", _) => members::invite(visit).await,
            (_, Some(id)) => members::change(visit, id).await,
            ("/accounts/2fa/totp/activate/", _) => mfa::activate_submit(visit).await,
            ("/accounts/2fa/totp/deactivate/", _) => mfa::deactivate_submit(visit).await,
            ("/accounts/2fa/recovery-codes/regenerate/", _) => mfa::regenerate_submit(visit).await,
            ("/accounts/google/connect/", _) => google::connect_submit(visit).await,
            ("/accounts/3rdparty/", _) => google::connections_submit(visit).await,
            _ => Ok(redirect(&url)),
        };
    }
    Ok(redirect(&url))
}

/// 用密碼再次確認身分。
pub async fn reauthenticate(visit: Visit) -> Answer {
    let user = required(&visit)?;
    let page = confirm_page(&visit, &user).await?;
    if page != visit.path {
        return Ok(redirect(&with_next(&visit, page)));
    }
    let limits = &visit.app.limits;
    let mut errors = Vec::new();
    if visit.is_post() {
        if limits.reauthenticate.check(&user.id.to_string()).is_err() {
            return Ok(too_many_page());
        }
        let form = visit.form();
        let password = form.text("password");
        if password.is_empty() {
            errors.push(REQUIRED.to_string());
        } else if let Some(attempt) = limits.attempt(&visit.address, &attempt_key(&visit, &user.email)) {
            if django::check_password(password, &user.password).await {
                limits.forgive(attempt);
                record(&visit, user.id, "password", &[("reauthenticated", json!(true))]);
                return resume(&visit).await;
            }
            notices::login_failed(&mut *visit.app.pool.acquire().await?, &user.email, &visit.address).await?;
            errors.push("不正確的密碼。".into());
        } else {
            errors.push(TOO_MANY.into());
        }
    }
    let password = password_field("password", "密碼", "current-password", FORGOT, &errors).value();
    pages::page(&visit, "account/reauthenticate.html", context! { form => context! { password } }).await
}

/// 用驗證碼再次確認身分。
pub async fn mfa_reauthenticate(visit: Visit) -> Answer {
    let user = required(&visit)?;
    let page = confirm_page(&visit, &user).await?;
    if page != visit.path {
        return Ok(redirect(&with_next(&visit, page)));
    }
    let mut errors = Vec::new();
    if visit.is_post() {
        if visit.app.limits.reauthenticate.check(&user.id.to_string()).is_err() {
            return Ok(too_many_page());
        }
        match mfa::check_code(&visit, &user, visit.form().text("code"), false).await? {
            Ok(id) => {
                record(&visit, user.id, "mfa", &[("id", json!(id)), ("type", json!("totp")), ("reauthenticated", json!(true))]);
                return resume(&visit).await;
            }
            Err(problem) => errors.push(problem),
        }
    }
    pages::page(&visit, "mfa/reauthenticate.html", context! { form => context! { code => context! { errors } } }).await
}

// ---- 登入 ----------------------------------------------------------------------------------

fn attempt_key(visit: &Visit, email: &str) -> String {
    let host = visit.headers.get(header::HOST).and_then(|value| value.to_str().ok()).unwrap_or("");
    format!("{host}:{}", email.to_lowercase())
}

/// 電子郵件欄位的問題；沒有問題時是空的。
fn email_problems(email: &str) -> Vec<String> {
    let length = email.chars().count();
    if email.is_empty() {
        return vec![REQUIRED.into()];
    }
    let mut problems = Vec::new();
    if !is_email(email) {
        problems.push("請輸入有效的電子郵件地址。".into());
    }
    if length > 320 {
        problems.push(format!("請確認這個值至多包含 320 個字 (目前為 {length} 個字)。"));
    }
    if email.contains('\0') {
        problems.push("不允許空（null）字元。".into());
    }
    problems
}

/// 首頁：成員到工作區，訪客到公開站。
pub async fn home(visit: Visit) -> Answer {
    Ok(crate::maintenance::never_cached(redirect(if visit.user().is_some() { "/app/" } else { "/articles/" })))
}

pub async fn index(visit: Visit) -> Answer {
    Ok(redirect(if visit.user().is_some() { HOME } else { LOGIN }))
}

pub async fn login(visit: Visit) -> Answer {
    let limits = &visit.app.limits;
    if visit.is_post() && limits.login.check(&visit.address).is_err() {
        return Ok(too_many_page());
    }
    if visit.user().is_some() {
        return Ok(redirect(&next(&visit).unwrap_or(HOME.into())));
    }
    if let Some((_, stage)) = pending(&visit).await? {
        return Ok(redirect(stage.page()));
    }
    let form = visit.form();
    let (email, password) = (form.text("login").trim(), form.text("password"));
    let (mut email_errors, mut password_errors, mut errors) = (Vec::new(), Vec::new(), Vec::new());
    if visit.is_post() {
        email_errors = email_problems(email);
        if password.is_empty() {
            password_errors.push(REQUIRED.to_string());
        }
        if email_errors.is_empty() && password_errors.is_empty() {
            let email = email.to_lowercase();
            match limits.attempt(&visit.address, &attempt_key(&visit, &email)) {
                None => errors.push(TOO_MANY.to_string()),
                Some(attempt) => match find_login(&visit, &email, password).await? {
                    Some(user) => {
                        limits.forgive(attempt);
                        // 停用的帳號密碼正確也算登入失敗。
                        if !user.is_active {
                            notices::login_failed(&mut *visit.app.pool.acquire().await?, &email, &visit.address).await?;
                        }
                        return begin_login(&visit, user, &email).await;
                    }
                    None => {
                        notices::login_failed(&mut *visit.app.pool.acquire().await?, &email, &visit.address).await?;
                        errors.push("您提供的電子郵件地址和／或密碼不正確。".into());
                    }
                },
            }
        }
    }
    let checked = if form.get("remember").is_some_and(|value| value != "false" && value != "False") { " checked" } else { "" };
    let form = context! {
        login => Field { name: "login", email: Some(email), attributes: EMAIL_LOOK, errors: &email_errors, ..Field::default() }.value(),
        password => password_field("password", "密碼", "current-password", FORGOT, &password_errors).value(),
        remember => context! { is_hidden => false, id_for_label => "id_remember", html => html(format!("<input type=\"checkbox\" name=\"remember\" id=\"id_remember\"{checked}>")) },
        non_field_errors => html(error_list(&errors, " nonfield\"")),
    };
    pages::page(&visit, "account/login.html", context! { form }).await
}

/// 電子郵件和密碼都相符的帳號，包含停用的。
async fn find_login(visit: &Visit, email: &str, password: &str) -> Result<Option<User>, Error> {
    let users = User::by_email(&visit.app.pool, email).await?;
    if users.is_empty() {
        // 花一樣的時間，才看不出這個帳號存不存在。
        django::hash_password(password).await;
    }
    let mut disabled = None;
    for user in users {
        if django::check_password(password, &user.password).await {
            if user.is_active {
                return Ok(Some(user));
            }
            disabled = Some(user);
        }
    }
    Ok(disabled)
}

/// 用已經綁定的 Google 帳號登入；之後的步驟和密碼登入相同。
pub async fn begin_social_login(visit: &Visit, user: User, target: Option<String>) -> Answer {
    let uid: Option<String> = sqlx::query_scalar(
        "SELECT uid FROM socialaccount_socialaccount WHERE user_id = $1 AND provider = 'google' ORDER BY last_login DESC LIMIT 1",
    )
    .bind(user.id)
    .fetch_optional(&visit.app.pool)
    .await?;
    record(visit, user.id, "socialaccount", &[("provider", json!("google")), ("uid", json!(uid))]);
    admit(visit, user, None, target).await
}

async fn begin_login(visit: &Visit, user: User, email: &str) -> Answer {
    record(visit, user.id, "password", &[("email", json!(email))]);
    // 0 代表關閉瀏覽器就登出。
    let remember = visit.form().get("remember").is_some_and(|value| value != "false" && value != "False");
    visit.put("_session_expiry", json!(if remember { 14 * 24 * 60 * 60 } else { 0 }));
    let target = next(visit);
    admit(visit, user, Some(email), target).await
}

/// 確認過是誰之後：停用的帳號不能登入，有雙因素驗證的要輸入驗證碼。
async fn admit(visit: &Visit, user: User, email: Option<&str>, target: Option<String>) -> Answer {
    if !user.is_active {
        return Ok(redirect("/accounts/inactive/"));
    }
    visit.put(LOGIN_HASH, json!(user.session_hash(&visit.app.config.secret_key)));
    if user.totp(&visit.app.pool).await?.is_none() || mfa::is_trusted(visit, &user).await? {
        return finish_login(visit, user.id, target).await;
    }
    let done = json!({ "data": {}, "handled": true });
    visit.put(
        PENDING,
        json!({
            "user_pk": user.id.simple().to_string(), "email_verification": "none", "signup": false, "redirect_url": target,
            "email": email, "phone": null, "signal_kwargs": null,
            "state": { "stages": {
                "login_by_code": done, "verify_phone": done, "verify_email": done,
                "mfa_authenticate": { "data": { "authentication_required": true } }, "mfa_trust": { "data": {} },
                "current": Stage::Code.name(),
            } },
            "initiated_at": unix_time(),
        }),
    );
    Ok(redirect(Stage::Code.page()))
}

#[derive(Clone, Copy, PartialEq)]
pub enum Stage {
    Code,
    Trust,
}

impl Stage {
    fn name(self) -> &'static str {
        if self == Stage::Code { "mfa_authenticate" } else { "mfa_trust" }
    }
    pub fn page(self) -> &'static str {
        if self == Stage::Code { "/accounts/2fa/authenticate/" } else { "/accounts/2fa/trust/" }
    }
}

/// 已經輸入密碼、還沒完成雙因素驗證的登入。
pub async fn pending(visit: &Visit) -> Result<Option<(User, Stage)>, Error> {
    let Some(login) = visit.get(PENDING).filter(|_| visit.user().is_none()) else { return Ok(None) };
    let stage = [Stage::Code, Stage::Trust].into_iter().find(|stage| login["state"]["stages"]["current"] == stage.name());
    let fresh = login["initiated_at"].as_f64().is_some_and(|at| unix_time() - at <= LOGIN_MINUTES * 60.0);
    let id = login["user_pk"].as_str().and_then(|id| Uuid::parse_str(id).ok());
    let user = match id.filter(|_| fresh) {
        Some(id) => User::find(&visit.app.pool, id).await?,
        None => None,
    };
    if let (Some(user), Some(stage)) = (user, stage) {
        // 輸入密碼之後，帳號不能被停用、改密碼或登出所有裝置。
        let expected = visit.get(LOGIN_HASH).and_then(|hash| hash.as_str().map(str::to_string)).unwrap_or_default();
        if user.is_active
            && django::same(&expected, &user.session_hash(&visit.app.config.secret_key))
            && user.totp(&visit.app.pool).await?.is_some()
        {
            return Ok(Some((user, stage)));
        }
    }
    clear_login(visit);
    visit.take(LOGIN_HASH);
    Ok(None)
}

/// 驗證碼正確，進到「記住這台裝置」。
pub fn advance(visit: &Visit) {
    if let Some(mut login) = visit.get(PENDING) {
        login["state"]["stages"]["mfa_authenticate"]["handled"] = json!(true);
        login["state"]["stages"]["current"] = json!(Stage::Trust.name());
        visit.put(PENDING, login);
    }
}

pub fn pending_target(visit: &Visit) -> Option<String> {
    visit.get(PENDING)?["redirect_url"].as_str().map(str::to_string)
}

/// 所有步驟都通過，真正登入。
pub async fn finish_login(visit: &Visit, id: Uuid, target: Option<String>) -> Answer {
    visit.take(PENDING);
    let expected = visit.take(LOGIN_HASH).and_then(|hash| hash.as_str().map(str::to_string)).unwrap_or_default();
    let mut tx = visit.app.pool.begin().await?;
    let user = User::lock(&mut tx, id).await?.filter(|user| user.is_active);
    let Some(user) = user.filter(|user| django::same(&expected, &user.session_hash(&visit.app.config.secret_key))) else {
        clear_login(visit);
        return Ok(redirect(LOGIN));
    };
    greet(&mut tx, user.id).await?;
    tx.commit().await?;
    visit.sign_in(user);
    Ok(redirect(&target.or_else(|| next(visit)).unwrap_or(HOME.into())))
}

/// 記下登入的時間和稽核記錄。
pub async fn greet(db: &mut sqlx::PgConnection, id: Uuid) -> sqlx::Result<()> {
    sqlx::query("UPDATE users_user SET last_login = now() WHERE id = $1").bind(id).execute(&mut *db).await?;
    audit_self(db, "login", id).await
}

pub async fn logout(visit: Visit) -> Answer {
    let target = next(&visit).unwrap_or("/".into());
    let user = visit.user();
    if visit.is_post() {
        if let Some(user) = user {
            audit_self(&mut *visit.app.pool.acquire().await?, "logout", user.id).await?;
            visit.sign_out();
        }
        clear_login(&visit);
        visit.take(RESET_KEY);
        return Ok(redirect(&target));
    }
    if user.is_none() {
        return Ok(redirect(&target));
    }
    pages::page(&visit, "account/logout.html", context! {}).await
}

pub async fn inactive(visit: Visit) -> Answer {
    pages::page(&visit, "account/inactive.html", context! {}).await
}

pub async fn signup(visit: Visit) -> Answer {
    if visit.is_post() && visit.app.limits.signup.check(&visit.address).is_err() {
        return Ok(too_many_page());
    }
    if visit.user().is_some() {
        return Ok(redirect(&next(&visit).unwrap_or(HOME.into())));
    }
    pages::page(&visit, "account/signup_closed.html", context! {}).await
}

pub async fn social_error(visit: Visit) -> Answer {
    pages::show(&visit, StatusCode::UNAUTHORIZED, "socialaccount/authentication_error.html", context! {}).await
}

pub async fn social_cancelled(visit: Visit) -> Answer {
    pages::page(&visit, "socialaccount/login_cancelled.html", context! {}).await
}

pub async fn unavailable(visit: Visit) -> Answer {
    pages::missing(&visit).await
}

// ---- 密碼 ----------------------------------------------------------------------------------

fn password_field<'a>(name: &'a str, label: &'a str, complete: &str, help: &'a str, errors: &'a [String]) -> Field<'a> {
    let attributes = match (complete, label) {
        ("current-password", "密碼") => "placeholder=\"密碼\" autocomplete=\"current-password\"",
        ("current-password", _) => "placeholder=\"目前密碼\" autocomplete=\"current-password\"",
        (_, "新密碼") => "placeholder=\"新密碼\" autocomplete=\"new-password\"",
        _ => "placeholder=\"新密碼(再次輸入)\" autocomplete=\"new-password\"",
    };
    Field { name, label, attributes, help, errors, ..Field::default() }
}

/// 檢查兩次輸入的新密碼，回傳各自的問題。
fn new_password(form: &Query, user: &User) -> (Vec<String>, Vec<String>) {
    let (first, second) = (form.text("password1"), form.text("password2"));
    let problems = if first.is_empty() { vec![REQUIRED.into()] } else { passwords::problems(first, &user.person()) };
    let again = if second.is_empty() {
        vec![REQUIRED.into()]
    } else if problems.is_empty() && first != second {
        vec!["您必須每次輸入相同的密碼。".into()]
    } else {
        Vec::new()
    };
    (problems, again)
}

pub async fn password_change(visit: Visit) -> Answer {
    let user = required(&visit)?;
    if visit.is_post() && visit.app.limits.change_password.check(&user.id.to_string()).is_err() {
        return Ok(too_many_page());
    }
    if !django::usable(&user.password) {
        return Ok(redirect("/accounts/password/set/"));
    }
    let (mut old_errors, mut errors, mut again) = (Vec::new(), Vec::new(), Vec::new());
    if visit.is_post() {
        let form = visit.form();
        let old = form.text("oldpassword");
        if old.is_empty() {
            old_errors.push(REQUIRED.to_string());
        } else if !django::check_password(old, &user.password).await {
            old_errors.push("請輸入您目前的密碼。".into());
        }
        (errors, again) = new_password(&form, &user);
        if old_errors.is_empty() && errors.is_empty() && again.is_empty() {
            let hash = django::hash_password(form.text("password1")).await;
            let mut user = User::clone(&user);
            let mut tx = visit.app.pool.begin().await?;
            user.set_password(&mut tx, hash).await?;
            audit_self(&mut tx, "password_changed", user.id).await?;
            tx.commit().await?;
            visit.tell(SUCCESS, "密碼修改完成。", "");
            mail::send_change(&visit, &user.email, "密碼已更改", "您的密碼已變更。").await;
            visit.stay_signed_in(user);
            return Ok(redirect(&next(&visit).unwrap_or("/accounts/password/change/".into())));
        }
    }
    let fields = [
        password_field("oldpassword", "目前密碼", "current-password", FORGOT, &old_errors).paragraph(),
        password_field("password1", "新密碼", "new-password", passwords::HELP, &errors).paragraph(),
        password_field("password2", "新密碼(再次輸入)", "new-password", "", &again).paragraph(),
    ];
    let form = context! { as_p => html(fields.join("\n\n  \n  ")) };
    pages::page(&visit, "account/password_change.html", context! { form }).await
}

pub fn reset_link(visit: &Visit, user: &User) -> String {
    let token = django::reset_token(&user.reset_subject(), &visit.app.config.secret_key);
    format!("{}/accounts/password/reset/key/{}-{token}/", visit.app.config.public_origin, user.id.simple())
}

pub async fn password_reset(visit: Visit) -> Answer {
    let form = visit.form();
    let email = form.text("email").trim();
    let mut errors = Vec::new();
    if visit.is_post() {
        errors = email_problems(email);
        if errors.is_empty() {
            let email = email.to_lowercase();
            if !visit.app.limits.reset_password(&visit.address, &email) {
                return Ok(too_many_page());
            }
            let users: Vec<User> = User::by_email(&visit.app.pool, &email).await?.into_iter().filter(|user| user.is_active).collect();
            for user in &users {
                let body = format!(
                    "您收到此電子郵件是因為您或其他人已請求重設您的帳戶密碼。\n如果您沒有請求重設密碼，則可以安全忽略此郵件。請點擊以下連結來重設您的密碼。\n\n{}",
                    reset_link(&visit, user)
                );
                mail::send_account(&visit, &email, "密碼重設電子郵件", &body).await;
            }
            if users.is_empty() {
                let host = visit.headers.get(header::HOST).and_then(|value| value.to_str().ok()).unwrap_or("");
                let body = format!(
                    "您會收到此封 Email 是因為您/或是有人嘗試使用 {email} 此 Email 存取帳號。然而，我們於資料庫中找不到任何關聯的帳號紀錄。\n\n若確定非您所為，請忽略此郵件。\n\n如果確定是您，您可以透過下列連結註冊一個帳號。\n\nhttp://{host}/accounts/signup/"
                );
                mail::send_account(&visit, &email, "未知帳戶", &body).await;
            }
            return Ok(redirect(&next(&visit).unwrap_or("/accounts/password/reset/done/".into())));
        }
    }
    let form = context! { email => Field { name: "email", email: Some(email), attributes: EMAIL_LOOK, errors: &errors, ..Field::default() }.value() };
    pages::page(&visit, "account/password_reset.html", context! { form }).await
}

pub async fn password_reset_done(visit: Visit) -> Answer {
    pages::page(&visit, "account/password_reset_done.html", context! {}).await
}

pub async fn password_reset_key_done(visit: Visit) -> Answer {
    pages::page(&visit, "account/password_reset_from_key_done.html", context! {}).await
}

/// 信裡的連結。先把 token 收進 session，再轉到沒有 token 的網址，避免從 Referer 洩漏。
pub async fn password_reset_key(visit: Visit, Path(link): Path<String>) -> Answer {
    let (uid, key) = link.split_once('-').unwrap_or((&link, ""));
    if visit.is_post() && visit.app.limits.reset_from_key.check(&visit.address).is_err() {
        return Ok(too_many_page());
    }
    if key.is_empty() || !uid.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return pages::missing(&visit).await;
    }
    let id = Uuid::parse_str(uid).ok();
    if visit.is_post() && id.is_none() {
        return pages::missing(&visit).await;
    }
    let from_session = key == "set-password";
    let token = if from_session {
        visit.get(RESET_KEY).and_then(|key| key.as_str().map(str::to_string)).unwrap_or_default()
    } else {
        key.to_string()
    };
    let secret = &visit.app.config.secret_key;
    let user = match id {
        Some(id) => User::find(&visit.app.pool, id).await?,
        None => None,
    };
    let user = user.filter(|user| user.is_active && django::reset_token_is_valid(&user.reset_subject(), &token, secret));
    let Some(mut user) = user else {
        let mut answer = pages::page(&visit, "account/password_reset_from_key.html", context! { token_fail => true }).await?;
        if !from_session {
            hide_referrer(&mut answer);
        }
        return Ok(answer);
    };
    if !from_session {
        visit.put(RESET_KEY, json!(token));
        let mut answer = redirect(&with_next(&visit, &visit.path.replace(&token, "set-password")));
        hide_referrer(&mut answer);
        return Ok(answer);
    }
    if let Some(other) = visit.user().filter(|other| other.id != user.id) {
        audit_self(&mut *visit.app.pool.acquire().await?, "logout", other.id).await?;
        visit.sign_out();
        visit.put(RESET_KEY, json!(token));
    }
    let (mut errors, mut again) = (Vec::new(), Vec::new());
    if visit.is_post() {
        let form = visit.form();
        (errors, again) = new_password(&form, &user);
        if errors.is_empty() && again.is_empty() {
            let hash = django::hash_password(form.text("password1")).await;
            let mut tx = visit.app.pool.begin().await?;
            // 同一個連結同時送出兩次時，只有第一次有效。
            let current = User::lock(&mut tx, user.id).await?;
            if !current.is_some_and(|user| user.is_active && django::reset_token_is_valid(&user.reset_subject(), &token, secret)) {
                return pages::page(&visit, "account/password_reset_from_key.html", context! { token_fail => true }).await;
            }
            user.set_password(&mut tx, hash).await?;
            audit_self(&mut tx, "password_reset", user.id).await?;
            tx.commit().await?;
            visit.app.limits.clear_attempts(&visit.address, &attempt_key(&visit, &user.email));
            visit.tell(SUCCESS, "密碼修改完成。", "");
            mail::send_change(&visit, &user.email, "密碼重設", "您的密碼已被重設。").await;
            return Ok(redirect(&next(&visit).unwrap_or("/accounts/password/reset/key/done/".into())));
        }
    }
    let form = context! {
        password1 => password_field("password1", "新密碼", "new-password", passwords::HELP, &errors).value(),
        password2 => password_field("password2", "新密碼(再次輸入)", "new-password", "", &again).value(),
    };
    pages::page(&visit, "account/password_reset_from_key.html", context! { form, action_url => visit.path.clone() }).await
}

fn hide_referrer(response: &mut Response) {
    response.headers_mut().insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
}

// ---- 啟用帳號 -------------------------------------------------------------------------------

pub fn activation_token(visit: &Visit, nonce: Uuid) -> String {
    Signer::activation(&visit.app.config.secret_key).dump(&json!(nonce), false)
}

fn activation_is_valid(visit: &Visit, user: &User, token: &str) -> bool {
    let nonce = Signer::activation(&visit.app.config.secret_key).load(token, Some(24 * 60 * 60));
    !user.is_active && user.pending_activation && nonce == Some(json!(user.activation_nonce))
}

async fn activation_expired(visit: &Visit) -> Answer {
    pages::show(visit, StatusCode::BAD_REQUEST, "users/activate.html", context! {}).await
}

pub async fn activation_link(visit: Visit, Path((id, token)): Path<(String, String)>) -> Answer {
    let id = Uuid::parse_str(&id).ok().filter(|uuid| uuid.to_string() == id);
    let user = match id {
        Some(id) => User::find(&visit.app.pool, id).await?,
        None => None,
    };
    let Some(user) = user else { return pages::missing(&visit).await };
    let mut answer = if activation_is_valid(&visit, &user, &token) {
        visit.put(ACTIVATION, json!({ "id": user.id, "token": token }));
        redirect(&format!("/accounts/activate/{}/", user.id))
    } else {
        activation_expired(&visit).await?
    };
    hide_referrer(&mut answer);
    Ok(answer)
}

pub async fn activation_form(visit: Visit, Id(id): Id) -> Answer {
    let mut tx = visit.app.pool.begin().await?;
    let user = if visit.is_post() { User::lock(&mut tx, id).await? } else { User::find(&visit.app.pool, id).await? };
    let Some(user) = user else { return pages::missing(&visit).await };
    let link = visit.get(ACTIVATION).unwrap_or_default();
    if link["id"] != json!(id) || !activation_is_valid(&visit, &user, link["token"].as_str().unwrap_or("")) {
        return activation_expired(&visit).await;
    }
    let form = visit.form();
    let (first, second) = (form.text("new_password1"), form.text("new_password2"));
    let (mut errors, mut again) = (Vec::new(), Vec::new());
    if visit.is_post() {
        if first.is_empty() {
            errors.push(REQUIRED.to_string());
        }
        if second.is_empty() {
            again.push(REQUIRED.to_string());
        } else if !first.is_empty() && first != second {
            again.push("輸入的兩個密碼不一致。".into());
        } else if !first.is_empty() {
            again = passwords::problems(second, &user.person());
        }
        if errors.is_empty() && again.is_empty() {
            let hash = django::hash_password(first).await;
            sqlx::query(
                "UPDATE users_user SET password = $2, is_active = true, pending_activation = false, activation_nonce = $3, updated_at = now() WHERE id = $1",
            )
            .bind(id)
            .bind(hash)
            .bind(Uuid::new_v4())
            .execute(&mut *tx)
            .await?;
            user.confirm_email(&mut tx).await?;
            audit_self(&mut tx, "activated", id).await?;
            tx.commit().await?;
            visit.take(ACTIVATION);
            visit.tell(SUCCESS, "帳號已啟用，請登入。", "");
            return Ok(redirect(LOGIN));
        }
    }
    let look = "autocomplete=\"new-password\"";
    let fields = [
        Field { name: "new_password1", label: "新密碼", attributes: look, help: passwords::HELP, errors: &errors, ..Field::default() }
            .value(),
        Field {
            name: "new_password2",
            label: "新密碼確認",
            attributes: look,
            help: "輸入與之前相同的密碼以進行驗證。",
            errors: &again,
            ..Field::default()
        }
        .value(),
    ];
    pages::page(&visit, "users/activate.html", context! { form => fields }).await
}
