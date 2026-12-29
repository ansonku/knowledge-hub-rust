//! 用 Google 登入、綁定和解除綁定。對應 allauth 的 Google provider 加上 users/adapters.py 的限制：
//!
//! - 不會自動建立帳號，也不會用電子郵件去對應帳號；要先登入，再從設定頁綁定。
//! - 綁定前要重新確認過身分，而且從頭到尾必須是同一個人、同一次登入。
//! - 有雙因素驗證的人，用 Google 登入後仍然要輸入驗證碼。

use std::time::Duration;

use axum::{
    http::{HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use minijinja::context;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    accounts::{self, forbidden_page, unix_time},
    config, django, mail,
    maintenance::never_cached,
    pages::{self, error_list, escape, html},
    users::{User, audit_self},
    visit::Visit,
    web::{Answer, redirect},
};

const CONNECTIONS: &str = "/accounts/3rdparty/";
const CALLBACK: &str = "/accounts/google/login/callback/";
const ISSUER: &str = "https://accounts.google.com";
/// session 裡的名稱和格式，和 allauth 相同：{代號: [內容, 時間, "google"]}。
const STATES: &str = "socialaccount_states";
const STATE_SECONDS: f64 = 600.0;
const MOST_STATES: usize = 10;
const OWNER: &str = "hub_google_link_owner";
const INFO: i64 = 20;
const ERROR: i64 = 40;

// ---- 前往 Google ------------------------------------------------------------------------------

fn states(visit: &Visit) -> Map<String, Value> {
    visit.get(STATES).and_then(|states| states.as_object().cloned()).unwrap_or_default()
}

fn saved_at(state: &Value) -> f64 {
    state[1].as_f64().unwrap_or(0.0)
}

fn keep_state(visit: &Visit, state: Value) -> String {
    let mut states = states(visit);
    states.retain(|_, state| unix_time() - saved_at(state) <= STATE_SECONDS);
    if states.len() > MOST_STATES {
        let oldest = states.iter().min_by(|a, b| saved_at(a.1).total_cmp(&saved_at(b.1))).map(|(id, _)| id.clone());
        oldest.map(|id| states.remove(&id));
    }
    let id = django::random_key(16);
    states.insert(id.clone(), json!([state, unix_time(), "google"]));
    visit.put(STATES, Value::Object(states));
    id
}

/// 每個代號只能用一次。
fn take_state(visit: &Visit, id: &str) -> Option<Value> {
    let mut states = states(visit);
    let mut state = states.remove(id).filter(|state| state[2] == "google")?;
    visit.put(STATES, Value::Object(states));
    (unix_time() - saved_at(&state) <= STATE_SECONDS).then(|| state[0].take())
}

fn callback_url(visit: &Visit) -> String {
    let host = visit.headers.get(header::HOST).and_then(|host| host.to_str().ok()).unwrap_or("");
    format!("{}://{host}{CALLBACK}", if visit.app.config.is_https() { "https" } else { "http" })
}

fn leave(visit: &Visit, google: &config::Google, process: &str, next: Option<String>, data: Value) -> Response {
    // PKCE：之後只有保有 verifier 的這個 session 能用 Google 給的代碼。
    let verifier = URL_SAFE_NO_PAD.encode(django::random_bytes::<96>());
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier));
    let mut state = json!({ "process": process, "data": data, "pkce_code_verifier": verifier });
    if let Some(next) = next {
        state["next"] = json!(next);
    }
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("client_id", &google.client_id)
        .append_pair("redirect_uri", &callback_url(visit))
        .append_pair("scope", "profile email")
        .append_pair("response_type", "code")
        .append_pair("state", &keep_state(visit, state))
        .append_pair("code_challenge_method", "S256")
        .append_pair("code_challenge", &challenge)
        .finish();
    never_cached(redirect(&format!("{}?{query}", google.authorize_url)))
}

pub async fn login(visit: Visit) -> Answer {
    let Some(google) = &visit.app.config.google else { return pages::missing(&visit).await };
    if visit.method == Method::GET {
        let is_connect = visit.query().get("process") == Some("connect");
        return Ok(never_cached(pages::page(&visit, "socialaccount/login.html", context! { is_connect }).await?));
    }
    let process = pages::param(&visit, "process").unwrap_or_else(|| "login".into());
    Ok(leave(&visit, google, &process, accounts::next(&visit), Value::Null))
}

pub async fn connect(visit: Visit) -> Answer {
    accounts::required(&visit)?;
    if !visit.is_post() {
        return Ok((StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "POST")]).into_response());
    }
    accounts::require_recent(&visit).await?;
    connect_submit(&visit).await
}

/// 已經確認過身分之後。
pub async fn connect_submit(visit: &Visit) -> Answer {
    let user = accounts::required(visit)?;
    let Some(google) = &visit.app.config.google else { return pages::missing(visit).await };
    if !accounts::confirmed_with_current_factor(visit, &user).await? {
        return Ok(forbidden_page());
    }
    let data = json!({ OWNER: user.id, "session_hash": user.session_hash(&visit.app.config.secret_key) });
    Ok(leave(visit, google, "connect", None, data))
}

// ---- 從 Google 回來 ---------------------------------------------------------------------------

async fn failed(visit: &Visit) -> Answer {
    pages::show(visit, StatusCode::UNAUTHORIZED, "socialaccount/authentication_error.html", context! {}).await
}

pub async fn callback(visit: Visit) -> Answer {
    if visit.app.config.google.is_none() {
        return pages::missing(&visit).await;
    }
    let mut response = never_cached(returned(&visit).await.unwrap_or_else(IntoResponse::into_response));
    // 網址裡有一次性的代碼。
    response.headers_mut().insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    Ok(response)
}

async fn returned(visit: &Visit) -> Answer {
    let Some(google) = &visit.app.config.google else { return pages::missing(visit).await };
    let state = pages::param(visit, "state").and_then(|id| take_state(visit, &id));
    let Some(state) = state else { return failed(visit).await };
    let query = visit.query();
    let (Some(code), None) = (query.get("code"), query.get("error")) else {
        let is_cancelled = query.get("error") == Some("access_denied");
        return if is_cancelled { Ok(redirect("/accounts/3rdparty/login/cancelled/")) } else { failed(visit).await };
    };
    let verifier = state["pkce_code_verifier"].as_str().unwrap_or("");
    let claims = match exchange(google, code, verifier, &callback_url(visit)).await {
        Ok(claims) => claims,
        Err(reason) => {
            // 原因不含代碼、權杖和密鑰。
            eprintln!("Google 登入失敗：{reason}");
            return failed(visit).await;
        }
    };
    if !is_first_use(visit, &claims).await? {
        return failed(visit).await;
    }
    let uid = claims["sub"].as_str().unwrap_or("").to_string();
    let linked: Option<Uuid> = sqlx::query_scalar(
        "UPDATE socialaccount_socialaccount SET extra_data = $2, last_login = now() WHERE provider = 'google' AND uid = $1 RETURNING user_id",
    )
    .bind(&uid)
    .bind(&claims)
    .fetch_optional(&visit.app.pool)
    .await?;
    let next = state["next"].as_str().map(str::to_string);
    match state["process"].as_str() {
        Some("connect") => link(visit, &state["data"], &uid, &claims, linked, next).await,
        Some("redirect") => Ok(redirect(next.as_deref().unwrap_or("/"))),
        _ => enter(visit, linked, next).await,
    }
}

/// 用代碼換到 ID token，取出裡面的資料。
async fn exchange(google: &config::Google, code: &str, verifier: &str, callback: &str) -> Result<Value, String> {
    let form = [
        ("redirect_uri", callback),
        ("grant_type", "authorization_code"),
        ("code", code),
        ("client_id", &google.client_id),
        ("client_secret", &google.client_secret),
        ("code_verifier", verifier),
    ];
    let form: Vec<(&str, String)> =
        form.into_iter().filter(|(_, value)| !value.is_empty()).map(|(name, value)| (name, value.to_string())).collect();
    let (url, client) = (google.token_url.clone(), google.client_id.clone());
    let job = move || {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(5)))
            .build()
            .into();
        let mut response = agent.post(&url).send_form(form).map_err(|_| "連不上 Google")?;
        let status = response.status().as_u16();
        let body: Value = response.body_mut().read_json().map_err(|_| format!("Google 的回應無法解讀（{status}）"))?;
        if !matches!(status, 200 | 201) || !body["access_token"].is_string() {
            return Err(format!("Google 沒有接受這個代碼（{status}）"));
        }
        read_token(body["id_token"].as_str().ok_or("Google 沒有回傳 ID token")?, &client, django::now()).map_err(str::to_string)
    };
    tokio::task::spawn_blocking(job).await.map_err(|error| error.to_string())?
}

/// ID token 是用 TLS 直接從 Google 拿到的，依照 OpenID Connect Core 3.1.3.7 可以不驗證簽章，但其他內容都要檢查。
fn read_token(token: &str, client: &str, now: i64) -> Result<Value, &'static str> {
    let mut parts = token.split('.');
    let (Some(_), Some(body), Some(_), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err("ID token 的格式不正確");
    };
    let body = URL_SAFE_NO_PAD.decode(body.trim_end_matches('=')).map_err(|_| "ID token 的格式不正確")?;
    let claims: Value = serde_json::from_slice(&body).map_err(|_| "ID token 的格式不正確")?;
    let for_us = match &claims["aud"] {
        Value::String(audience) => audience == client,
        Value::Array(audiences) => audiences.iter().any(|audience| audience == client),
        _ => false,
    };
    if claims["iss"] != ISSUER {
        return Err("ID token 不是 Google 發出的");
    }
    if !for_us {
        return Err("ID token 是給其他網站的");
    }
    if claims["exp"].as_f64().is_none_or(|until| until <= now as f64) {
        return Err("ID token 已經過期");
    }
    match claims["sub"].as_str() {
        Some(uid) if !uid.is_empty() && uid.chars().count() <= 191 => Ok(claims),
        _ => Err("ID token 沒有帳號的代號"),
    }
}

/// 有編號（jti）的 ID token 只能用一次。
async fn is_first_use(visit: &Visit, claims: &Value) -> sqlx::Result<bool> {
    let (Some(token), Some(until)) = (claims["jti"].as_str(), claims["exp"].as_f64()) else { return Ok(true) };
    let key = format!("rust:google-token:{}", django::hex(&Sha256::digest(token)));
    let sql = "INSERT INTO hub_security_cache (cache_key, value, expires) VALUES ($1, '', to_timestamp($2)) ON CONFLICT DO NOTHING";
    Ok(sqlx::query(sql).bind(key).bind(until).execute(&visit.app.pool).await?.rows_affected() == 1)
}

/// 用已經綁定的 Google 帳號登入。
async fn enter(visit: &Visit, linked: Option<Uuid>, next: Option<String>) -> Answer {
    if let Some(user) = visit.user() {
        let states = visit.get(STATES).filter(|_| linked == Some(user.id));
        audit_self(&mut *visit.app.pool.acquire().await?, "logout", user.id).await?;
        visit.sign_out();
        if let Some(states) = states {
            visit.put(STATES, states);
        }
    }
    let user = match linked {
        Some(id) => User::lock(&mut *visit.app.pool.acquire().await?, id).await?,
        None => None,
    };
    match user {
        Some(user) => accounts::begin_social_login(visit, user, next).await,
        None => pages::page(visit, "account/signup_closed.html", context! {}).await,
    }
}

/// 把 Google 帳號綁定到現在登入的人。
async fn link(visit: &Visit, data: &Value, uid: &str, claims: &Value, linked: Option<Uuid>, next: Option<String>) -> Answer {
    let Some(user) = visit.user() else { return failed(visit).await };
    let hash = user.session_hash(&visit.app.config.secret_key);
    let is_same_person = data[OWNER] == user.id.to_string() && django::same(data["session_hash"].as_str().unwrap_or(""), &hash);
    if !is_same_person || !accounts::confirmed_with_current_factor(visit, &user).await? {
        return failed(visit).await;
    }
    let is_ours = match linked {
        Some(owner) => owner == user.id,
        None => {
            let mut db = visit.app.pool.begin().await?;
            let added = sqlx::query(
                "INSERT INTO socialaccount_socialaccount (provider, uid, last_login, date_joined, extra_data, user_id)
                 VALUES ('google', $1, now(), now(), $2, $3) ON CONFLICT DO NOTHING",
            )
            .bind(uid)
            .bind(claims)
            .bind(user.id)
            .execute(&mut *db)
            .await?;
            let is_added = added.rows_affected() == 1;
            if is_added {
                sqlx::query("UPDATE users_user SET updated_at = now() WHERE id = $1").bind(user.id).execute(&mut *db).await?;
                audit_self(&mut db, "google_linked", user.id).await?;
            }
            db.commit().await?;
            if is_added {
                mail::send_change(visit, &user.email, "已連接第三方帳號", "來自 Google 的第三方帳號已連結至您的帳號。").await;
            }
            is_added
        }
    };
    if is_ours {
        visit.tell(INFO, "已建立第三方帳號關聯。", "");
    } else {
        visit.tell(ERROR, "該第三方帳號已連結至其他帳戶。", "");
    }
    Ok(redirect(next.as_deref().unwrap_or(CONNECTIONS)))
}

// ---- 綁定的帳號 -------------------------------------------------------------------------------

pub async fn connections(visit: Visit) -> Answer {
    accounts::required(&visit)?;
    connections_submit(&visit).await
}

pub async fn connections_submit(visit: &Visit) -> Answer {
    let user = accounts::required(visit)?;
    let accounts: Vec<i32> = sqlx::query_scalar("SELECT id FROM socialaccount_socialaccount WHERE user_id = $1 ORDER BY id")
        .bind(user.id)
        .fetch_all(&visit.app.pool)
        .await?;
    let form = visit.form();
    let chosen = form.text("account");
    let (mut errors, mut general) = (Vec::new(), Vec::new());
    if visit.is_post() {
        match chosen.parse::<i32>().ok().filter(|id| accounts.contains(id)) {
            _ if chosen.is_empty() => errors.push(accounts::REQUIRED.to_string()),
            None => errors.push("選擇有效的選項： 此選擇不在可用的選項中。".into()),
            // 沒有密碼的人解除最後一個綁定，就再也無法登入。
            Some(_) if accounts.len() == 1 && !django::usable(&user.password) => general.push("您的帳號沒有設置密碼。".into()),
            Some(id) => return unlink(visit, &user, id).await,
        }
    }
    let label = escape(&user.username);
    let choices: Vec<String> = accounts
        .iter()
        .enumerate()
        .map(|(at, id)| {
            let checked = if *id.to_string() == *chosen { " checked" } else { "" };
            let invalid = if errors.is_empty() { "" } else { " aria-invalid=\"true\"" };
            format!(
                "<div>\n    <label for=\"id_account_{at}\"><input type=\"radio\" name=\"account\" value=\"{id}\" required{invalid} id=\"id_account_{at}\"{checked}>\n {label}</label>\n\n</div>"
            )
        })
        .collect();
    let list = |errors: &[String], class| error_list(errors, class);
    let as_p = format!(
        "{}{}<p>\n    <label>Account：</label>\n    <div id=\"id_account\">{}\n</div>\n</p>",
        list(&general, " nonfield\""),
        list(&errors, "\" id=\"id_account_error\""),
        choices.concat()
    );
    pages::page(visit, "socialaccount/connections.html", context! { form => context! { accounts, as_p => html(as_p) } }).await
}

async fn unlink(visit: &Visit, user: &User, id: i32) -> Answer {
    accounts::require_recent(visit).await?;
    let mut db = visit.app.pool.begin().await?;
    let gone = sqlx::query("DELETE FROM socialaccount_socialaccount WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(user.id)
        .execute(&mut *db)
        .await?;
    if gone.rows_affected() == 1 {
        audit_self(&mut db, "google_unlinked", user.id).await?;
    }
    db.commit().await?;
    mail::send_change(visit, &user.email, "已取消第三方帳號關聯", "已移除來自 Google 的第三方帳戶與您的帳戶關聯。").await;
    visit.tell(INFO, "已中斷第三方帳號關聯。", "");
    Ok(redirect(CONNECTIONS))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(claims: Value) -> String {
        format!("{}.{}.x", URL_SAFE_NO_PAD.encode("{}"), URL_SAFE_NO_PAD.encode(claims.to_string()))
    }

    #[test]
    fn only_tokens_for_this_site_are_accepted() {
        let good = json!({ "iss": ISSUER, "aud": "us", "exp": 100, "sub": "1" });
        assert!(read_token(&token(good.clone()), "us", 99).is_ok());
        assert!(read_token(&token(good.clone()), "us", 100).is_err());
        for (name, value) in [
            ("iss", json!("https://evil.example")),
            ("aud", json!("them")),
            ("aud", json!([])),
            ("exp", Value::Null),
            ("sub", json!("")),
            ("sub", json!(1)),
        ] {
            let mut bad = good.clone();
            bad[name] = value;
            assert!(read_token(&token(bad), "us", 1).is_err(), "{name}");
        }
        assert!(read_token("a.b", "us", 1).is_err());
    }
}
