//! 雙因素驗證：驗證器 App、復原碼和「10 天內不再詢問」。

use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::Utc;
use minijinja::context;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use qrcode::{Color, EcLevel, QrCode};
use serde_json::{Value, json};
use sqlx::PgConnection;

use crate::{
    accounts::{self, REQUIRED, Stage, TOO_MANY},
    django::{self, Signer},
    mail,
    pages::{self, local_time},
    site::Site,
    users::{Totp, User, audit_self},
    visit::{ERROR, SUCCESS, Visit},
    web::{Answer, Error, redirect},
};

const INDEX: &str = "/accounts/2fa/";
const WRONG: &str = "不正確的代碼。";
const SECRET: &str = "mfa.totp.secret";
const AFTER_SETUP: &str = "mfa_after_setup";
const TRUST_REQUESTED: &str = "mfa_trust_requested";
const TRUST_SECONDS: i64 = 10 * 24 * 60 * 60;
/// 沒有容易看錯的 0、O、1、I。
pub const CODE_LETTERS: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const CODES: usize = 10;

/// 使用者輸入的驗證碼可能有空白或連字號。
fn digits(code: &str) -> String {
    code.chars().filter(|c| !c.is_ascii_punctuation() && !c.is_whitespace()).collect::<String>().to_lowercase()
}

/// 檢查驗證碼；`recovery` 時也接受復原碼。正確時回傳驗證器的編號。
pub async fn check_code(visit: &Visit, user: &User, code: &str, recovery: bool) -> Result<Result<i64, String>, Error> {
    let code = code.trim();
    if code.is_empty() {
        return Ok(Err(REQUIRED.into()));
    }
    let limits = &visit.app.limits;
    let key = format!("mfa-auth-user-{}", user.id);
    if limits.attempt(&visit.address, &key).is_none() {
        return Ok(Err(TOO_MANY.into()));
    }
    let config = &visit.app.config;
    // 鎖住這一筆，同一組復原碼才不會同時被用兩次。
    let mut tx = visit.app.pool.begin().await?;
    let Some(mut totp) = user.lock_totp(&mut tx).await? else { return Ok(Err(WRONG.into())) };
    let secret = config
        .mfa
        .decrypt(totp.data["secret"].as_str().unwrap_or(""))
        .ok_or(Error::Broken("無法解開驗證器的密鑰，請檢查 MFA_ENCRYPTION_KEY"))?;
    let plain = digits(code);
    let mut valid = django::totp_is_valid(&secret, &plain) && limits.used_codes.first((user.id, plain));
    if !valid && recovery {
        let normal: String = code.to_uppercase().chars().filter(|c| c.is_alphanumeric()).collect();
        valid = totp.use_recovery_code(&[
            django::recovery_verifier(&normal, &config.secret_key),
            django::recovery_verifier(code, &config.secret_key),
        ]);
    }
    if !valid {
        return Ok(Err(WRONG.into()));
    }
    sqlx::query("UPDATE mfa_authenticator SET data = $2, last_used_at = now() WHERE id = $1")
        .bind(totp.id)
        .bind(&totp.data)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    limits.clear_attempts(&visit.address, &key);
    Ok(Ok(totp.id))
}

/// 沒有確認身分的原因。
pub enum Refused {
    TooMany,
    Wrong(&'static str),
}

impl Refused {
    pub fn text(&self) -> &'static str {
        match self {
            Refused::TooMany => "嘗試次數太多，請稍後再試。",
            Refused::Wrong(text) => text,
        }
    }
}

/// 重要的操作之前確認是本人：有開雙因素驗證的用驗證碼，其他的用密碼。這裡不收復原碼。
pub async fn confirm(visit: &Visit, user: &User, code: &str, password: &str) -> Result<Result<(), Refused>, Error> {
    let (limits, config) = (&visit.app.limits, &visit.app.config);
    let key = format!("mfa-auth-user-{}", user.id);
    if limits.attempt(&visit.address, &key).is_none() {
        return Ok(Err(Refused::TooMany));
    }
    if let Some(totp) = user.totp(&visit.app.pool).await? {
        let secret = config
            .mfa
            .decrypt(totp.data["secret"].as_str().unwrap_or(""))
            .ok_or(Error::Broken("無法解開驗證器的密鑰，請檢查 MFA_ENCRYPTION_KEY"))?;
        let code: String = code.split_whitespace().collect();
        if !django::totp_is_valid(&secret, &code) || !limits.used_codes.first((user.id, code)) {
            return Ok(Err(Refused::Wrong("驗證碼不正確。")));
        }
    } else if !django::check_password(password, &user.password).await {
        return Ok(Err(Refused::Wrong("密碼不正確。")));
    }
    limits.clear_attempts(&visit.address, &key);
    Ok(Ok(()))
}

// ---- 記住這台裝置 ----------------------------------------------------------------------------

/// 改密碼、換驗證器或登出所有裝置之後都會不同，記住的裝置就失效。
async fn fingerprint(visit: &Visit, user: &User) -> sqlx::Result<String> {
    let rows: Vec<(i64, String, Option<String>)> =
        sqlx::query_as("SELECT id, type, data->>'seed' FROM mfa_authenticator WHERE user_id = $1 ORDER BY id")
            .bind(user.id)
            .fetch_all(&visit.app.pool)
            .await?;
    let mut parts = vec![user.id.to_string(), user.password.clone()];
    for (id, kind, seed) in rows {
        parts.extend([id.to_string(), kind]);
        parts.extend(seed);
    }
    let secret = &visit.app.config.secret_key;
    let setup = django::hex(&django::salted_hmac("allauth.mfa.trust", &parts.join("|"), secret));
    Ok(django::hex(&django::salted_hmac("users.mfa.trust", &format!("{setup}|{}", user.session_version), secret)))
}

fn trusted(visit: &Visit) -> Vec<Value> {
    let cookie = visit.cookie("mfa_trusted").and_then(|value| Signer::trust(&visit.app.config.secret_key).load(value, None));
    let Some(Value::Array(list)) = cookie else { return Vec::new() };
    list.into_iter().filter(|entry| entry[1].as_i64().is_some_and(|at| at + TRUST_SECONDS > django::now())).collect()
}

pub async fn is_trusted(visit: &Visit, user: &User) -> Result<bool, Error> {
    let list = trusted(visit);
    if list.is_empty() {
        return Ok(false);
    }
    let own = fingerprint(visit, user).await?;
    Ok(list.iter().any(|entry| entry[0].as_str().is_some_and(|value| django::same(value, &own))))
}

pub async fn authenticate(visit: Visit) -> Answer {
    let (user, stage) = match stage(&visit).await? {
        Ok(found) => found,
        Err(page) => return Ok(page),
    };
    if stage != Stage::Code {
        return Ok(redirect("/accounts/login/"));
    }
    let mut errors = Vec::new();
    if visit.is_post() {
        let form = visit.form();
        if form.get("trust") == Some("on") {
            visit.put(TRUST_REQUESTED, json!(true));
        } else {
            visit.take(TRUST_REQUESTED);
        }
        match check_code(&visit, &user, form.text("code"), true).await? {
            Ok(id) => {
                accounts::record(&visit, user.id, "mfa", &[("id", json!(id)), ("type", json!("totp"))]);
                accounts::advance(&visit);
                return Ok(redirect(Stage::Trust.page()));
            }
            Err(problem) => errors.push(problem),
        }
    }
    pages::page(&visit, "mfa/authenticate.html", context! { form => context! { code => context! { errors } } }).await
}

/// 登入進行到哪一步；已經登入或沒有在登入時，回傳要轉去的頁面。
async fn stage(visit: &Visit) -> Result<Result<(User, Stage), axum::response::Response>, Error> {
    if visit.user().is_some() {
        return Ok(Err(redirect(&accounts::next(visit).unwrap_or("/app/".into()))));
    }
    Ok(accounts::pending(visit).await?.ok_or_else(|| redirect("/accounts/login/")))
}

/// 最後一步：驗證碼已經正確，完成登入，並依照勾選記住這台裝置。
pub async fn trust(visit: Visit) -> Answer {
    let (user, stage) = match stage(&visit).await? {
        Ok(found) => found,
        Err(page) => return Ok(page),
    };
    if stage != Stage::Trust {
        return Ok(redirect("/accounts/login/"));
    }
    let target = accounts::pending_target(&visit);
    let remember = visit.take(TRUST_REQUESTED).is_some();
    let answer = accounts::finish_login(&visit, user.id, target).await?;
    if remember && visit.user().is_some() {
        let mut list = trusted(&visit);
        list.push(json!([fingerprint(&visit, &user).await?, django::now()]));
        let value = Signer::trust(&visit.app.config.secret_key).dump(&Value::Array(list), false);
        visit.set_cookie("mfa_trusted", &value, Some(TRUST_SECONDS), true);
    }
    Ok(answer)
}

// ---- 管理驗證器 ------------------------------------------------------------------------------

pub async fn index(visit: Visit) -> Answer {
    let user = accounts::required(&visit)?;
    let totp = user.totp(&visit.app.pool).await?;
    let shown = totp.as_ref().map(|totp| {
        context! { created_at => local_time(&visit, totp.created_at), last_used_at => totp.last_used_at.map(|at| local_time(&visit, at)) }
    });
    let extra = context! {
        authenticators => context! { totp => shown },
        recovery_left => totp.as_ref().map_or(0, Totp::codes_left),
        recovery_total => CODES,
        admin_required => user.must_set_up_mfa(&visit.app.pool).await?,
    };
    pages::page(&visit, "mfa/index.html", extra).await
}

/// 只保留本站的路徑。
fn local_path(value: &str) -> bool {
    value.starts_with('/') && !value.starts_with("//") && !value.contains('\\')
}

async fn issuer(visit: &Visit) -> Result<String, Error> {
    let name = Site::current(&visit.app.pool).await?.name.replace(':', " ");
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    Ok(if name.is_empty() || name == "Knowledge Hub" { "Knowledge Hub".into() } else { format!("Knowledge Hub - {name}") })
}

fn qr_code(url: &str) -> Result<String, Error> {
    let code = QrCode::with_error_correction_level(url, EcLevel::M).map_err(|_| Error::Broken("無法產生 QR Code"))?;
    let (width, size) = (code.width(), code.width() + 8);
    let mut path = String::new();
    for (at, color) in code.to_colors().into_iter().enumerate() {
        if color == Color::Dark {
            let (x, y) = (at % width + 4, at / width + 4);
            path += &format!("M{x},{y}H{}V{}H{x}z", x + 1, y + 1);
        }
    }
    Ok(format!(
        "<?xml version='1.0' encoding='UTF-8'?>\n<svg width=\"{size}mm\" height=\"{size}mm\" version=\"1.1\" viewBox=\"0 0 {size} {size}\" xmlns=\"http://www.w3.org/2000/svg\"><path d=\"{path}\" fill=\"#000000\" fill-opacity=\"1\" fill-rule=\"nonzero\" stroke=\"none\" /></svg>"
    ))
}

/// 啟用之前的檢查；`Some` 是要先去的頁面。
async fn before_setup(visit: &Visit) -> Result<(), Error> {
    if let Some(user) = visit.user() {
        let unverified: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM account_emailaddress WHERE user_id = $1 AND NOT verified)")
            .bind(user.id)
            .fetch_one(&visit.app.pool)
            .await?;
        if unverified {
            visit.tell(ERROR, "您不能在驗證您的電子郵件地址之前啟用雙重驗證。", "");
            return Err(redirect(INDEX).into());
        }
    }
    accounts::require_recent(visit).await?;
    if visit.member()?.totp(&visit.app.pool).await?.is_some() {
        return Err(redirect("/accounts/2fa/totp/deactivate/").into());
    }
    Ok(())
}

pub async fn activate(visit: Visit) -> Answer {
    if let Some(target) = visit.query().get("next").filter(|target| local_path(target)) {
        visit.put(AFTER_SETUP, json!(target));
    }
    if visit.is_post() {
        return activate_submit(&visit).await;
    }
    before_setup(&visit).await?;
    setup_page(&visit, django::totp_secret(), Vec::new()).await
}

async fn setup_page(visit: &Visit, secret: String, errors: Vec<String>) -> Answer {
    const KEEP: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');
    visit.put(SECRET, json!(visit.app.config.mfa.encrypt(&secret)));
    let (user, issuer) = (visit.member()?, issuer(visit).await?);
    let url =
        format!("otpauth://totp/{}?secret={secret}&issuer={}", utf8_percent_encode(&user.email, KEEP), utf8_percent_encode(&issuer, KEEP));
    let picture = format!("data:image/svg+xml;base64,{}", STANDARD.encode(qr_code(&url)?));
    let form = context! { secret, code => context! { errors } };
    pages::page(visit, "mfa/totp/activate_form.html", context! { form, totp_svg_data_uri => pages::html(picture) }).await
}

/// 產生新的一組復原碼，舊的立刻失效。資料庫只留 HMAC。
fn new_codes(visit: &Visit, data: &mut Value) -> Vec<String> {
    let codes: Vec<String> = (0..CODES).map(|_| django::random_text(8, CODE_LETTERS)).collect();
    data["recovery_verifiers"] = codes.iter().map(|code| django::recovery_verifier(code, &visit.app.config.secret_key)).collect();
    codes.iter().map(|code| format!("{}-{}", &code[..4], &code[4..])).collect()
}

/// 鎖住自己的帳號；處理期間被停用或登出的話不能繼續。
async fn lock_self(visit: &Visit, db: &mut PgConnection) -> Result<User, Error> {
    let (own, secret) = (visit.member()?, &visit.app.config.secret_key);
    let user = User::lock(db, own.id).await?.filter(|user| user.is_active && user.session_hash(secret) == own.session_hash(secret));
    user.ok_or_else(|| redirect("/accounts/login/").into())
}

pub async fn activate_submit(visit: &Visit) -> Answer {
    before_setup(visit).await?;
    let user = visit.member()?;
    let config = &visit.app.config;
    let stored = visit.get(SECRET).and_then(|secret| config.mfa.decrypt(secret.as_str()?));
    let secret = stored.unwrap_or_else(django::totp_secret);
    let form = visit.form();
    let code = digits(form.text("code"));
    let key = format!("mfa-auth-user-{}", user.id);
    let problem = if form.text("code").trim().is_empty() {
        Some(REQUIRED)
    } else if visit.app.limits.attempt(&visit.address, &key).is_none() {
        Some("請稍候，您已經送出過多次的請求。")
    } else if !django::totp_is_valid(&secret, &code) {
        Some(WRONG)
    } else {
        None
    };
    if let Some(problem) = problem {
        return setup_page(visit, secret, vec![problem.into()]).await;
    }
    visit.app.limits.clear_attempts(&visit.address, &key);
    let mut tx = visit.app.pool.begin().await?;
    let mut user = lock_self(visit, &mut tx).await?;
    if user.lock_totp(&mut tx).await?.is_some() {
        return Ok(redirect(INDEX));
    }
    let mut data = json!({ "secret": config.mfa.encrypt(&secret) });
    let codes = new_codes(visit, &mut data);
    sqlx::query("INSERT INTO mfa_authenticator (user_id, type, data, created_at) VALUES ($1, 'totp', $2, $3)")
        .bind(user.id)
        .bind(data)
        .bind(Utc::now())
        .execute(&mut *tx)
        .await?;
    user.revoke_sessions(&mut tx).await?;
    audit_self(&mut tx, "mfa_enabled", user.id).await?;
    tx.commit().await?;
    visit.take(SECRET);
    accounts::clear_records(visit);
    mail::send_change(visit, &user.email, "驗證器已啟用", "驗證器已啟用。").await;
    visit.stay_signed_in(user);
    let done_url = visit.take(AFTER_SETUP).and_then(|target| target.as_str().map(str::to_string)).unwrap_or(INDEX.into());
    let answer = pages::page(visit, "users/recovery_codes.html", context! { codes, done_url }).await?;
    // 這一頁只顯示復原碼，訊息留到下一頁。
    visit.tell(SUCCESS, "驗證器已啟用。", "");
    Ok(answer)
}

pub async fn deactivate(visit: Visit) -> Answer {
    let user = accounts::required(&visit)?;
    let Some(totp) = user.totp(&visit.app.pool).await? else { return pages::missing(&visit).await };
    if visit.is_post() {
        return deactivate_submit(&visit).await;
    }
    accounts::require_recent(&visit).await?;
    pages::page(&visit, "mfa/totp/deactivate_form.html", context! { left => totp.codes_left() }).await
}

pub async fn deactivate_submit(visit: &Visit) -> Answer {
    accounts::require_recent(visit).await?;
    let mut tx = visit.app.pool.begin().await?;
    let mut user = lock_self(visit, &mut tx).await?;
    if user.lock_totp(&mut tx).await?.is_none() {
        return pages::missing(visit).await;
    }
    sqlx::query("DELETE FROM mfa_authenticator WHERE user_id = $1").bind(user.id).execute(&mut *tx).await?;
    user.revoke_sessions(&mut tx).await?;
    audit_self(&mut tx, "mfa_disabled", user.id).await?;
    tx.commit().await?;
    accounts::clear_records(visit);
    visit.tell(SUCCESS, "驗證器已停用。", "");
    mail::send_change(visit, &user.email, "驗證器已停用", "驗證器已停用。").await;
    visit.stay_signed_in(user);
    Ok(redirect(INDEX))
}

pub async fn regenerate(visit: Visit) -> Answer {
    let user = accounts::required(&visit)?;
    if visit.is_post() {
        return regenerate_submit(&visit).await;
    }
    match user.totp(&visit.app.pool).await? {
        Some(totp) => pages::page(&visit, "users/recovery_regenerate.html", context! { left => totp.codes_left() }).await,
        None => Ok(redirect(INDEX)),
    }
}

pub async fn regenerate_submit(visit: &Visit) -> Answer {
    accounts::require_recent(visit).await?;
    let user = visit.member()?;
    let mut tx = visit.app.pool.begin().await?;
    let Some(mut totp) = user.lock_totp(&mut tx).await? else { return Ok(redirect(INDEX)) };
    let codes = new_codes(visit, &mut totp.data);
    sqlx::query("UPDATE mfa_authenticator SET data = $2 WHERE id = $1").bind(totp.id).bind(&totp.data).execute(&mut *tx).await?;
    audit_self(&mut tx, "mfa_recovery_regenerated", user.id).await?;
    tx.commit().await?;
    pages::page(visit, "users/recovery_codes.html", context! { codes, regenerated => true, done_url => INDEX }).await
}
