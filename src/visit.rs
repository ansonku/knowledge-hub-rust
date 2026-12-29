//! 一次瀏覽的狀態：登入的帳號、session、CSRF 和要顯示一次的訊息。格式和 Django 相同，兩邊可以共用 cookie。

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use axum::{
    body::to_bytes,
    extract::{ConnectInfo, FromRequestParts, RawPathParams, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header, request::Parts},
    middleware::Next,
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::{
    App,
    django::{self, Signer},
    pages,
    users::{Role, User},
    web::{self, Error, Query},
};

const TWO_WEEKS: i64 = 14 * 24 * 60 * 60;
const CSRF_SECONDS: i64 = 364 * 24 * 60 * 60;
const FORM_BYTES: usize = 2_621_440;
const LETTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
const BACKEND: &str = "allauth.account.auth_backends.AuthenticationBackend";

pub const SUCCESS: i64 = 25;
pub const WARNING: i64 = 30;
pub const ERROR: i64 = 40;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---- Session -------------------------------------------------------------------------------

#[derive(Default)]
struct Session {
    /// 資料庫裡的鍵；`None` 代表還沒有存過。
    key: Option<String>,
    /// 換了新的鍵之後，舊的那一筆要刪掉。
    stale: Option<String>,
    data: Map<String, Value>,
    modified: bool,
    had_cookie: bool,
}

impl Session {
    async fn load(app: &App, cookie: Option<&str>) -> sqlx::Result<Self> {
        let mut session = Session { had_cookie: cookie.is_some(), ..Session::default() };
        let Some(key) = cookie.filter(|key| key.len() >= 8) else { return Ok(session) };
        let found: Option<String> =
            sqlx::query_scalar("SELECT session_data FROM django_session WHERE session_key = $1 AND expire_date > now()")
                .bind(key.replace('\0', ""))
                .fetch_optional(&app.pool)
                .await?;
        if let Some(data) = found {
            session.key = Some(key.to_string());
            if let Some(Value::Object(data)) = Signer::sessions(&app.config.secret_key).load(&data, None) {
                session.data = data;
            }
        }
        Ok(session)
    }

    fn renew(&mut self) {
        self.stale = self.stale.take().or(self.key.take());
        self.key = None;
        self.modified = true;
    }

    fn flush(&mut self) {
        self.renew();
        self.data.clear();
    }
}

enum Plan {
    Nothing,
    Remove(String),
    Save { key: String, is_new: bool, stale: Option<String>, data: String, expiry: Option<i64> },
}

// ---- CSRF ----------------------------------------------------------------------------------

#[derive(Default)]
struct Csrf {
    secret: Option<String>,
    send: bool,
    /// cookie 的格式不對。
    problem: Option<&'static str>,
}

fn csrf_problem(token: &str) -> Option<&'static str> {
    if token.chars().count() != 32 && token.chars().count() != 64 {
        Some("has incorrect length")
    } else if !token.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        Some("has invalid characters")
    } else {
        None
    }
}

fn letter(byte: u8) -> usize {
    LETTERS.iter().position(|&letter| letter == byte).unwrap_or(0)
}

/// 每次送出不同的樣子，壓縮後的長度才不會洩漏祕密（BREACH）。
fn mask(secret: &str) -> String {
    let mask = django::random_key(32);
    let cipher = secret.bytes().zip(mask.bytes()).map(|(s, m)| char::from(LETTERS[(letter(s) + letter(m)) % LETTERS.len()]));
    mask.chars().chain(cipher).collect()
}

fn unmask(token: &str) -> String {
    if token.len() != 64 {
        return token.to_string();
    }
    let (mask, cipher) = token.as_bytes().split_at(32);
    let count = LETTERS.len();
    cipher.iter().zip(mask).map(|(&c, &m)| char::from(LETTERS[(letter(c) + count - letter(m)) % count])).collect()
}

impl Csrf {
    fn of(cookie: Option<&str>) -> Self {
        let Some(cookie) = cookie else { return Csrf::default() };
        match csrf_problem(cookie) {
            None => Csrf { secret: Some(unmask(cookie)), ..Csrf::default() },
            problem => Csrf { secret: Some(django::random_key(32)), send: true, problem },
        }
    }
}

// ---- 訊息 ----------------------------------------------------------------------------------

#[derive(Clone)]
pub struct Message {
    pub level: i64,
    pub text: String,
    pub tag: String,
}

#[derive(Default)]
struct Messages {
    list: Vec<Message>,
    had_cookie: bool,
    used: bool,
    added: bool,
}

impl Messages {
    fn load(secret: &str, cookie: Option<&str>) -> Self {
        let Some(cookie) = cookie.filter(|value| !value.is_empty()) else { return Messages::default() };
        let mut messages = Messages { had_cookie: true, ..Messages::default() };
        match Signer::messages(secret).load(cookie, None) {
            Some(Value::Array(items)) => {
                // ["__json_message", 是否為 HTML, 等級, 文字, 標籤]
                messages.list = items
                    .iter()
                    .filter(|item| item[0] == "__json_message")
                    .filter_map(|item| {
                        let tag = item[4].as_str().unwrap_or("").to_string();
                        Some(Message { level: item[2].as_i64()?, text: item[3].as_str()?.to_string(), tag })
                    })
                    .collect();
            }
            _ => messages.used = true,
        }
        messages
    }

    fn cookie(&self, secret: &str) -> Option<String> {
        if self.list.is_empty() || (self.used && !self.added) {
            return None;
        }
        let mut kept = self.list.as_slice();
        loop {
            let items: Vec<Value> = kept.iter().map(|m| json!(["__json_message", 0, m.level, m.text, m.tag])).collect();
            let value = Signer::messages(secret).dump(&Value::Array(items), true);
            // cookie 放不下時先捨棄舊的。
            if value.len() <= 2048 || kept.len() == 1 {
                return Some(value);
            }
            kept = &kept[1..];
        }
    }
}

// ---- 一次瀏覽 -------------------------------------------------------------------------------

pub struct Inner {
    pub app: App,
    pub method: Method,
    pub path: String,
    query: Option<String>,
    pub headers: HeaderMap,
    pub address: String,
    cookies: HashMap<String, String>,
    /// 表單的內容；重新執行暫停的請求時會換掉。
    form: Mutex<Arc<Query>>,
    user: Mutex<Option<Arc<User>>>,
    session: Mutex<Session>,
    csrf: Mutex<Csrf>,
    messages: Mutex<Messages>,
    set_cookies: Mutex<Vec<String>>,
}

#[derive(Clone)]
pub struct Visit(Arc<Inner>);

impl std::ops::Deref for Visit {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Visit {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Error> {
        parts.extensions.get::<Visit>().cloned().ok_or(Error::Broken("這個網址沒有經過 visit"))
    }
}

fn cookies(headers: &HeaderMap) -> HashMap<String, String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.split_once('='))
        .map(|(name, value)| (name.trim().to_string(), value.trim().trim_matches('"').to_string()))
        .collect()
}

fn text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

impl Visit {
    async fn start(app: App, request: &Parts, form: Query) -> sqlx::Result<Self> {
        let headers = request.headers.clone();
        let cookies = cookies(&headers);
        let cookie = |name: &str| cookies.get(name).map(String::as_str);
        let mut session = Session::load(&app, cookie("sessionid")).await?;
        let user = signed_in(&app, &mut session).await?;
        let peer = request.extensions.get::<ConnectInfo<SocketAddr>>().map(|info| info.0);
        let address = peer.map(|peer| web::client_address(&headers, peer)).unwrap_or_default();
        let csrf = Mutex::new(Csrf::of(cookie("csrftoken")));
        let messages = Mutex::new(Messages::load(&app.config.secret_key, cookie("messages")));
        Ok(Visit(Arc::new(Inner {
            method: request.method.clone(),
            path: request.uri.path().to_string(),
            query: request.uri.query().map(str::to_string),
            address,
            cookies,
            form: Mutex::new(Arc::new(form)),
            user: Mutex::new(user.map(Arc::new)),
            session: Mutex::new(session),
            csrf,
            messages,
            set_cookies: Mutex::default(),
            headers,
            app,
        })))
    }

    pub fn is_post(&self) -> bool {
        self.method == Method::POST
    }

    pub fn full_path(&self) -> String {
        match &self.query {
            Some(query) if !query.is_empty() => format!("{}?{query}", self.path),
            _ => self.path.clone(),
        }
    }

    pub fn raw_query(&self) -> &str {
        self.query.as_deref().unwrap_or("")
    }

    pub fn query(&self) -> Query {
        Query::of(self.query.as_deref())
    }

    pub fn form(&self) -> Arc<Query> {
        lock(&self.form).clone()
    }

    pub fn replace_form(&self, form: Query) {
        *lock(&self.form) = Arc::new(form);
    }

    pub fn cookie(&self, name: &str) -> Option<&str> {
        self.cookies.get(name).map(String::as_str)
    }

    pub fn set_cookie(&self, name: &str, value: &str, max_age: Option<i64>, http_only: bool) {
        self.set_cookie_at("/", name, value, max_age, http_only);
    }

    /// 只在 `path` 底下送出的 cookie。
    pub fn set_cookie_at(&self, path: &str, name: &str, value: &str, max_age: Option<i64>, http_only: bool) {
        let mut cookie = format!("{name}={value}");
        if let Some(seconds) = max_age {
            let expires = (Utc::now() + Duration::seconds(seconds)).format("%a, %d %b %Y %H:%M:%S GMT");
            cookie += &format!("; expires={expires}");
        }
        if http_only {
            cookie += "; HttpOnly";
        }
        if let Some(seconds) = max_age {
            cookie += &format!("; Max-Age={seconds}");
        }
        cookie += &format!("; Path={path}; SameSite=Lax");
        if self.app.config.is_https() {
            cookie += "; Secure";
        }
        lock(&self.set_cookies).push(cookie);
    }

    pub fn drop_cookie(&self, name: &str) {
        lock(&self.set_cookies).push(format!("{name}=\"\"; expires=Thu, 01 Jan 1970 00:00:00 GMT; Max-Age=0; Path=/; SameSite=Lax"));
    }

    // ---- 帳號

    pub fn user(&self) -> Option<Arc<User>> {
        lock(&self.user).clone()
    }

    /// 已登入的帳號；用在確定登入之後。
    pub fn member(&self) -> Result<Arc<User>, Error> {
        self.user().ok_or(Error::SignedOut)
    }

    /// 可以做管理工作的帳號；用在任何人都看得到、但只有管理員能改的網址。
    pub async fn require_admin(&self) -> Result<Arc<User>, Error> {
        let user = self.user().filter(|user| user.role == Role::Admin).ok_or(Error::Forbidden)?;
        if user.must_set_up_mfa(&self.app.pool).await? { Err(Error::MfaRequired) } else { Ok(user) }
    }

    fn sign(&self, user: &User) {
        let hash = user.session_hash(&self.app.config.secret_key);
        let mut session = lock(&self.session);
        session.data.insert("_auth_user_id".into(), json!(user.id));
        session.data.insert("_auth_user_backend".into(), json!(BACKEND));
        session.data.insert("_auth_user_hash".into(), json!(hash));
        session.modified = true;
    }

    /// Django 的 login()：換新的 session 和 CSRF，舊的不能再用。
    pub fn sign_in(&self, user: User) {
        {
            let mut session = lock(&self.session);
            if session.data.contains_key("_auth_user_id") {
                session.flush();
            } else {
                session.renew();
            }
        }
        self.sign(&user);
        *lock(&self.csrf) = Csrf { secret: Some(django::random_key(32)), send: true, problem: None };
        *lock(&self.user) = Some(Arc::new(user));
    }

    /// 改了密碼或 session_version 之後，保留目前這個 session，其他裝置都會登出。
    pub fn stay_signed_in(&self, user: User) {
        lock(&self.session).renew();
        self.sign(&user);
        *lock(&self.user) = Some(Arc::new(user));
    }

    /// 帳號資料有變更，之後的處理要看到新的內容。
    pub fn refresh(&self, user: User) {
        *lock(&self.user) = Some(Arc::new(user));
    }

    pub fn sign_out(&self) {
        lock(&self.session).flush();
        *lock(&self.user) = None;
    }

    // ---- Session

    pub fn get(&self, name: &str) -> Option<Value> {
        lock(&self.session).data.get(name).cloned()
    }

    pub fn put(&self, name: &str, value: Value) {
        let mut session = lock(&self.session);
        session.data.insert(name.to_string(), value);
        session.modified = true;
    }

    pub fn take(&self, name: &str) -> Option<Value> {
        let mut session = lock(&self.session);
        // shift_remove 保留其他項目的順序。
        let found = session.data.shift_remove(name);
        session.modified |= found.is_some();
        found
    }

    // ---- CSRF 與訊息

    /// 給表單或前端用的 token，並在回應附上 cookie。
    pub fn csrf_token(&self) -> String {
        let token = self.spare_csrf_token();
        lock(&self.csrf).send = true;
        token
    }

    /// 同上，但還不確定頁面會不會用到。
    pub fn spare_csrf_token(&self) -> String {
        let mut csrf = lock(&self.csrf);
        mask(csrf.secret.get_or_insert_with(|| django::random_key(32)))
    }

    pub fn tell(&self, level: i64, text: impl Into<String>, tag: &str) {
        let mut messages = lock(&self.messages);
        messages.list.push(Message { level, text: text.into(), tag: tag.into() });
        messages.added = true;
    }

    /// 取出所有訊息；顯示過就不再保留。
    pub fn messages(&self) -> Vec<Message> {
        let mut messages = lock(&self.messages);
        messages.used = true;
        messages.added = false;
        std::mem::take(&mut messages.list)
    }

    /// 檢查請求是不是從本站的頁面送出；不是的話回傳原因。
    fn csrf_error(&self) -> Option<String> {
        if matches!(self.method, Method::GET | Method::HEAD | Method::OPTIONS | Method::TRACE) {
            return None;
        }
        let config = &self.app.config;
        let secure = config.is_https() && text(&self.headers, "x-forwarded-proto") == Some("https");
        let host = text(&self.headers, "host").unwrap_or("");
        let trusted = config.is_https().then_some(config.public_origin.as_str());
        if let Some(origin) = text(&self.headers, "origin") {
            let own = format!("{}://{host}", if secure { "https" } else { "http" });
            if origin != own && Some(origin) != trusted {
                return Some(format!("Origin checking failed - {origin} does not match any trusted origins."));
            }
        } else if secure {
            let Some(referer) = text(&self.headers, "referer") else {
                return Some("Referer checking failed - no Referer.".into());
            };
            let Some((scheme, rest)) = referer.split_once("://") else {
                return Some("Referer checking failed - Referer is malformed.".into());
            };
            if scheme != "https" {
                return Some("Referer checking failed - Referer is insecure while host is secure.".into());
            }
            let from = rest.split(['/', '?', '#']).next().unwrap_or("").to_lowercase();
            let own = config.public_origin.trim_start_matches("https://").to_lowercase();
            if from != own && from != host.to_lowercase() {
                return Some(format!("Referer checking failed - {referer} does not match any trusted origins."));
            }
        }
        let csrf = lock(&self.csrf);
        if let Some(problem) = csrf.problem {
            return Some(format!("CSRF cookie {problem}."));
        }
        let Some(secret) = &csrf.secret else { return Some("CSRF cookie not set.".into()) };
        let form = self.form();
        let (token, place) = match form.get("csrfmiddlewaretoken").filter(|token| self.is_post() && !token.is_empty()) {
            Some(token) => (token, "POST"),
            None => match text(&self.headers, "x-csrftoken") {
                Some(token) => (token, "the 'X-Csrftoken' HTTP header"),
                None => return Some("CSRF token missing.".into()),
            },
        };
        let problem = csrf_problem(token).or_else(|| (!django::same(&unmask(token), secret)).then_some("incorrect"));
        problem.map(|problem| format!("CSRF token from {place} {problem}."))
    }

    /// 存下 session，把要設定的 cookie 加到回應。
    async fn finish(&self, mut response: Response) -> Response {
        if let Err(error) = self.save_session(response.status()).await {
            return error.into_response();
        }
        {
            let csrf = lock(&self.csrf);
            if let Some(secret) = csrf.secret.as_ref().filter(|_| csrf.send) {
                self.set_cookie("csrftoken", secret, Some(CSRF_SECONDS), false);
            }
        }
        {
            let messages = lock(&self.messages);
            match messages.cookie(&self.app.config.secret_key) {
                Some(value) if messages.added => self.set_cookie("messages", &value, None, true),
                None if messages.had_cookie => self.drop_cookie("messages"),
                _ => {}
            }
        }
        let headers = response.headers_mut();
        headers.append(header::VARY, HeaderValue::from_static("Cookie"));
        for cookie in lock(&self.set_cookies).drain(..) {
            if let Ok(value) = HeaderValue::from_str(&cookie) {
                headers.append(header::SET_COOKIE, value);
            }
        }
        response
    }

    /// 決定 session 要怎麼存；這裡拿著鎖，不能等待資料庫。
    fn plan(&self, status: StatusCode) -> Plan {
        let mut session = lock(&self.session);
        // 已經存過的 session 就算清空了也留著，和 Django 相同。
        if session.data.is_empty() && session.key.is_none() {
            if session.had_cookie {
                self.drop_cookie("sessionid");
            }
            return session.stale.take().map_or(Plan::Nothing, Plan::Remove);
        }
        if !session.modified || status == StatusCode::INTERNAL_SERVER_ERROR {
            return Plan::Nothing;
        }
        let is_new = session.key.is_none();
        let key = session.key.get_or_insert_with(|| django::random_text(32, b"abcdefghijklmnopqrstuvwxyz0123456789")).clone();
        Plan::Save {
            key,
            is_new,
            stale: session.stale.take(),
            data: Signer::sessions(&self.app.config.secret_key).dump(&Value::Object(session.data.clone()), true),
            expiry: session.data.get("_session_expiry").and_then(Value::as_i64),
        }
    }

    async fn save_session(&self, status: StatusCode) -> Result<(), Error> {
        let (key, is_new, stale, data, expiry) = match self.plan(status) {
            Plan::Nothing => return Ok(()),
            Plan::Remove(key) => {
                sqlx::query("DELETE FROM django_session WHERE session_key = $1").bind(key).execute(&self.app.pool).await?;
                return Ok(());
            }
            Plan::Save { key, is_new, stale, data, expiry } => (key, is_new, stale, data, expiry),
        };
        let age = expiry.filter(|&seconds| seconds != 0).unwrap_or(TWO_WEEKS);
        let until: DateTime<Utc> = Utc::now() + Duration::seconds(age);
        let mut tx = self.app.pool.begin().await?;
        if let Some(stale) = stale {
            sqlx::query("DELETE FROM django_session WHERE session_key = $1").bind(stale).execute(&mut *tx).await?;
        }
        let sql = if is_new {
            "INSERT INTO django_session (session_key, session_data, expire_date) VALUES ($1, $2, $3)"
        } else {
            "UPDATE django_session SET session_data = $2, expire_date = $3 WHERE session_key = $1"
        };
        let done = sqlx::query(sql).bind(&key).bind(data).bind(until).execute(&mut *tx).await?;
        if done.rows_affected() == 0 {
            // 處理期間已經在別處登出，不能讓這個 session 復活。
            return Err(Error::Invalid(
                json!({ "detail": "The request's session was deleted before the request completed. The user may have logged out in a concurrent request, for example." }),
            ));
        }
        tx.commit().await?;
        // 0 代表關閉瀏覽器就登出。
        self.set_cookie("sessionid", &key, (expiry != Some(0)).then_some(age), true);
        Ok(())
    }
}

async fn signed_in(app: &App, session: &mut Session) -> sqlx::Result<Option<User>> {
    let text = |name: &str| session.data.get(name).and_then(Value::as_str);
    let Some(id) = text("_auth_user_id").and_then(|id| Uuid::parse_str(id).ok()) else { return Ok(None) };
    if text("_auth_user_backend") != Some(BACKEND) {
        return Ok(None);
    }
    let Some(user) = User::find(&app.pool, id).await?.filter(|user| user.is_active) else { return Ok(None) };
    if !django::same(text("_auth_user_hash").unwrap_or(""), &user.session_hash(&app.config.secret_key)) {
        session.flush();
        return Ok(None);
    }
    Ok(Some(user))
}

// ---- 套用在一組網址上 -------------------------------------------------------------------------

/// 帳號的網頁：表單一律檢查 CSRF。
pub async fn page(State(app): State<App>, request: Request, next: Next) -> Response {
    let (mut parts, body) = request.into_parts();
    let Ok(body) = to_bytes(body, FORM_BYTES).await else {
        return web::empty(StatusCode::PAYLOAD_TOO_LARGE);
    };
    let is_form = text(&parts.headers, "content-type").is_some_and(|kind| kind.starts_with("application/x-www-form-urlencoded"));
    let form = Query::of(is_form.then(|| std::str::from_utf8(&body).ok()).flatten());
    let visit = match Visit::start(app, &parts, form).await {
        Ok(visit) => visit,
        Err(error) => return Error::from(error).into_response(),
    };
    parts.extensions.insert(visit.clone());
    let request = Request::from_parts(parts, body.into());
    let response = match visit.csrf_error() {
        Some(_) => pages::show(&visit, StatusCode::FORBIDDEN, "users/csrf_failure.html", minijinja::context! {})
            .await
            .unwrap_or_else(Error::into_response),
        None => next.run(request).await,
    };
    visit.finish(response).await
}

/// 沒有這個網頁。
pub async fn missing(app: App, parts: Parts) -> Response {
    match Visit::start(app, &parts, Query::of(None)).await {
        Ok(visit) => {
            let response = pages::missing(&visit).await.unwrap_or_else(Error::into_response);
            visit.finish(response).await
        }
        Err(error) => Error::from(error).into_response(),
    }
}

/// 誰可以使用這組 API。
#[derive(Clone, Copy, PartialEq)]
pub enum Need {
    Anyone,
    Member,
    /// 成員可以看，Editor 和 Admin 才能改。
    Editor,
    Admin,
    /// 同上，但對其他人來說沒有這個網址。
    HiddenAdmin,
}

#[derive(Clone)]
pub struct Gate {
    pub app: App,
    pub need: Need,
    /// 回應一定附上 CSRF cookie。
    pub csrf_cookie: bool,
}

/// JSON API：登入時檢查 CSRF，再檢查權限，最後才看方法是否存在。順序和 Django REST framework 相同。
pub async fn api(State(gate): State<Gate>, request: Request, next: Next) -> Response {
    let (mut parts, body) = request.into_parts();
    // 連結本和公開留言的 id 寫法不對就是沒有這個網址，不論是誰、用什麼方法；其他的先檢查權限。
    let is_id = |raw: &str| Uuid::parse_str(raw).is_ok_and(|id| id.to_string() == raw);
    if matches!(gate.need, Need::HiddenAdmin | Need::Anyone)
        && let Ok(params) = RawPathParams::from_request_parts(&mut parts, &()).await
        && params.iter().any(|(_, value)| !is_id(value))
    {
        return web::no_such_page();
    }
    // 編號一定要是數字，否則沒有這個網址。
    if let Ok(params) = RawPathParams::from_request_parts(&mut parts, &()).await
        && params.iter().any(|(name, value)| name == "number" && !value.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return web::no_such_page();
    }
    let visit = match Visit::start(gate.app, &parts, Query::of(None)).await {
        Ok(visit) => visit,
        Err(error) => return Error::from(error).into_response(),
    };
    parts.extensions.insert(visit.clone());
    let parts_method = &visit.method;
    let request = Request::from_parts(parts, body);
    let user = visit.user();
    let refused = match user.as_ref().and_then(|_| visit.csrf_error()) {
        Some(reason) => Err(Error::Denied(format!("CSRF Failed: {reason}"))),
        None => match (gate.need, &user) {
            (Need::Anyone, _) => Ok(()),
            (Need::HiddenAdmin, user) if user.as_ref().is_none_or(|user| user.role != Role::Admin) => Err(Error::NoPage),
            (_, None) => Err(Error::SignedOut),
            (Need::Member, Some(_)) => Ok(()),
            (Need::Editor, Some(user))
                if user.role == Role::Viewer && !matches!(*parts_method, Method::GET | Method::HEAD | Method::OPTIONS) =>
            {
                Err(Error::Forbidden)
            }
            (Need::Editor, Some(_)) => Ok(()),
            (Need::Admin, Some(user)) if user.role != Role::Admin => Err(Error::Forbidden),
            (Need::Admin | Need::HiddenAdmin, Some(user)) => match user.must_set_up_mfa(&visit.app.pool).await {
                Ok(false) => Ok(()),
                Ok(true) => Err(Error::MfaRequired),
                Err(error) => Err(error.into()),
            },
        },
    };
    let response = match refused {
        Ok(()) => next.run(request).await,
        Err(error) => error.into_response(),
    };
    if gate.csrf_cookie {
        visit.csrf_token();
    }
    visit.finish(response).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csrf_tokens_look_different_but_match() {
        let secret = django::random_key(32);
        let (a, b) = (mask(&secret), mask(&secret));
        assert!(a != b && a.len() == 64);
        assert!(unmask(&a) == secret && unmask(&b) == secret && unmask(&secret) == secret);
        assert_eq!(csrf_problem(&a), None);
        assert_eq!(csrf_problem("x"), Some("has incorrect length"));
        assert_eq!(csrf_problem(&"-".repeat(32)), Some("has invalid characters"));
    }

    #[test]
    fn messages_survive_the_cookie_and_are_shown_once() {
        let mut messages = Messages { added: true, ..Messages::default() };
        messages.list.push(Message { level: SUCCESS, text: "密碼修改完成。".into(), tag: "members".into() });
        let cookie = messages.cookie("secret").unwrap();
        let mut back = Messages::load("secret", Some(&cookie));
        assert_eq!((back.list[0].text.as_str(), back.list[0].tag.as_str()), ("密碼修改完成。", "members"));
        assert!(Messages::load("other", Some(&cookie)).list.is_empty());
        back.used = true;
        back.list.clear();
        assert_eq!(back.cookie("secret"), None);
    }

    #[test]
    fn too_many_messages_keep_the_newest() {
        let text = |n: usize| format!("{n}{}", django::random_key(300));
        let list = (0..12).map(|n| Message { level: ERROR, text: text(n), tag: String::new() }).collect();
        let cookie = Messages { list, added: true, ..Messages::default() }.cookie("secret").unwrap();
        assert!(cookie.len() <= 2048);
        assert!(Messages::load("secret", Some(&cookie)).list.last().unwrap().text.starts_with("11"));
    }
}
