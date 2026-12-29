//! 所有 API 共用的部分：錯誤、標頭、查詢參數。回應要和 Django 版相同。

use axum::{
    Json,
    body::Body,
    extract::{FromRequestParts, Path, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header, request::Parts},
    middleware::Next,
    response::{IntoResponse, Response},
};
use chrono::{DateTime, SecondsFormat, Timelike, Utc};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use crate::App;

pub type Answer = Result<Response, Error>;

#[derive(Debug)]
pub enum Error {
    /// 找不到資料；內容是 Django 的模型名稱，用來組出相同的訊息。
    Missing(&'static str),
    /// 找不到，沒有更多說明。
    NoPage,
    /// 輸入不正確，回 400 和這段 JSON。
    Invalid(Value),
    /// 太頻繁，幾秒後才能再試。
    Throttled(u64),
    /// 同上，有自己的說明。
    TooMany(&'static str, u64),
    SignedOut,
    Forbidden,
    /// 403 和這段說明。
    Denied(String),
    MfaRequired,
    /// 已經準備好的回應，例如轉址。
    Reply(Box<Response>),
    /// 其他狀態和說明。
    Status(StatusCode, String),
    Database(sqlx::Error),
    Broken(&'static str),
}

impl From<Response> for Error {
    fn from(response: Response) -> Self {
        Error::Reply(Box::new(response))
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        eprintln!("檔案錯誤：{error}");
        Error::Broken("無法讀寫檔案")
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Error::Database(error)
    }
}

fn detail(status: StatusCode, text: &str) -> Response {
    (status, Json(json!({ "detail": text }))).into_response()
}

fn too_many(text: String, seconds: u64) -> Response {
    let mut response = detail(StatusCode::TOO_MANY_REQUESTS, &text);
    response.headers_mut().insert(header::RETRY_AFTER, seconds.into());
    response
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        match self {
            Error::SignedOut => detail(StatusCode::FORBIDDEN, "Authentication credentials were not provided."),
            Error::Forbidden => detail(StatusCode::FORBIDDEN, "你沒有執行此操作的權限。"),
            Error::Denied(text) => detail(StatusCode::FORBIDDEN, &text),
            Error::MfaRequired => {
                // Django REST framework 把錯誤裡的值都轉成文字，所以是 "True" 而不是 true。
                let body = json!({ "detail": "管理員需要先開啟雙因素驗證，才能使用管理功能。", "mfa_required": "True" });
                (StatusCode::FORBIDDEN, Json(body)).into_response()
            }
            Error::Reply(response) => *response,
            Error::NoPage => detail(StatusCode::NOT_FOUND, "找不到資源。"),
            Error::Status(status, text) => detail(status, &text),
            Error::TooMany(text, seconds) => too_many(format!("{text} Expected available in {seconds} seconds."), seconds),
            Error::Broken(problem) => {
                eprintln!("程式錯誤：{problem}");
                detail(StatusCode::INTERNAL_SERVER_ERROR, "Server error.")
            }
            Error::Missing(model) => {
                (StatusCode::NOT_FOUND, Json(json!({ "detail": format!("No {model} matches the given query.") }))).into_response()
            }
            Error::Invalid(body) => (StatusCode::BAD_REQUEST, Json(body)).into_response(),
            Error::Throttled(seconds) => {
                let unit = if seconds == 1 { "second" } else { "seconds" };
                too_many(format!("Request was throttled. Expected available in {seconds} {unit}."), seconds)
            }
            Error::Database(error) => {
                // 細節只寫進記錄，不給使用者看。
                eprintln!("資料庫錯誤：{error}");
                (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "detail": "Server error." }))).into_response()
            }
        }
    }
}

pub fn reply(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

pub fn ok(body: Value) -> Answer {
    Ok(Json(body).into_response())
}

/// 時間寫成 Django 的格式：有微秒才寫小數。
pub fn time(value: DateTime<Utc>) -> String {
    let format = if value.nanosecond() == 0 { SecondsFormat::Secs } else { SecondsFormat::Micros };
    value.to_rfc3339_opts(format, true)
}

/// 同上，換成網站的時區。Django REST framework 的序列化器用這種寫法。
pub fn local_time(app: &App, value: DateTime<Utc>) -> String {
    let format = if value.nanosecond() == 0 { SecondsFormat::Secs } else { SecondsFormat::Micros };
    value.with_timezone(&app.config.time_zone).to_rfc3339_opts(format, true)
}

/// 查詢參數。同一個名稱出現多次時取最後一個，和 Django 相同。
pub struct Query(Vec<(String, String)>);

impl Query {
    pub fn of(raw: Option<&str>) -> Self {
        Query(form_urlencoded::parse(raw.unwrap_or("").as_bytes()).into_owned().collect())
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.iter().rev().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }

    /// 同上，沒有時是空字串。
    pub fn text(&self, name: &str) -> &str {
        self.get(name).unwrap_or("")
    }

    pub fn pairs(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(name, value)| (name.as_str(), value.as_str()))
    }

    pub fn encoded(&self) -> String {
        form_urlencoded::Serializer::new(String::new()).extend_pairs(&self.0).finish()
    }
}

/// 不開放的方法：`Allow` 由 Axum 補上。
pub async fn method_not_allowed(method: Method) -> Response {
    (StatusCode::METHOD_NOT_ALLOWED, Json(json!({ "detail": format!("不被允許的方法 \"{method}\"。") }))).into_response()
}

/// 網址裡的 id。和 Django 的 `<uuid:…>` 一樣只收小寫、有連字號的寫法，其他都當成沒有這個網址。
pub struct Id(pub Uuid);

impl<S: Send + Sync> FromRequestParts<S> for Id {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Response> {
        if let Ok(Path(raw)) = Path::<String>::from_request_parts(parts, state).await
            && let Ok(id) = Uuid::parse_str(&raw)
            && id.to_string() == raw
        {
            return Ok(Id(id));
        }
        Err(no_such_page())
    }
}

/// 網址裡的兩個 id，例如文件和版本。
pub struct Ids(pub Uuid, pub Uuid);

impl<S: Send + Sync> FromRequestParts<S> for Ids {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Response> {
        let id = |raw: &str| Uuid::parse_str(raw).ok().filter(|id| id.to_string() == raw);
        if let Ok(Path((a, b))) = Path::<(String, String)>::from_request_parts(parts, state).await
            && let (Some(a), Some(b)) = (id(&a), id(&b))
        {
            return Ok(Ids(a, b));
        }
        Err(no_such_page())
    }
}

/// 沒有這個網址。只差結尾的斜線時轉過去，和 Django 的 APPEND_SLASH 相同。
pub async fn not_found(State(app): State<App>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let uri = parts.uri.clone();
    let path = uri.path();
    if !path.ends_with('/') {
        let wanted = format!("{path}/");
        let probe = Request::builder().method(Method::OPTIONS).uri(&wanted).body(Body::empty());
        // OPTIONS 不會執行任何功能：有這個網址回 405，沒有回 404。`//` 開頭會被瀏覽器當成其他網站。
        if !path.starts_with("//")
            && let Ok(probe) = probe
            && let Ok(answer) = crate::routes(app.clone()).oneshot(probe).await
            && answer.status() != StatusCode::NOT_FOUND
        {
            let query = uri.query().map(|query| format!("?{query}")).unwrap_or_default();
            return (StatusCode::MOVED_PERMANENTLY, [(header::LOCATION, wanted + &query)]).into_response();
        }
    }
    if path.starts_with("/api/") { no_such_page() } else { crate::visit::missing(app, parts).await }
}

pub fn no_such_page() -> Response {
    (StatusCode::NOT_FOUND, axum::response::Html("<!doctype html><title>找不到頁面</title><h1>找不到頁面</h1>")).into_response()
}

/// Django 的 never_cache。
pub async fn never_cache(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    forbid_cache(&mut response);
    response
}

pub fn forbid_cache(response: &mut Response) {
    let now = Utc::now().format("%a, %d %b %Y %H:%M:%S GMT").to_string();
    let headers = response.headers_mut();
    headers.insert(header::EXPIRES, HeaderValue::from_str(&now).expect("日期只有 ASCII"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("max-age=0, no-cache, no-store, must-revalidate, private"));
}

/// 每個請求都會經過：檢查網域、擋掉其他網站對 API 的呼叫，並加上安全標頭。
pub async fn guard(State(app): State<App>, mut request: Request, next: Next) -> Response {
    let api = request.uri().path().starts_with("/api/");
    // Django REST framework 的 GET 不附帶 HEAD，集合和標籤例外。改用 OPTIONS 往下送，會得到 405 和正確的 Allow。
    let is_taxonomy = ["/api/tags/", "/api/categories/"].iter().any(|start| request.uri().path().starts_with(start));
    if api && !is_taxonomy && request.method() == Method::HEAD {
        *request.method_mut() = Method::OPTIONS;
    }
    let mut response = if let Some(blocked) = crate::maintenance::block(&app, request.uri().path()) {
        blocked
    } else if api && from_elsewhere(request.headers()) {
        (StatusCode::FORBIDDEN, Json(json!({ "detail": "此 API 僅供本站使用。" }))).into_response()
    } else if let Some(blocked) = crate::setup::block(&app, request.uri().path()).await {
        blocked
    } else if !app.config.allows_host(request.headers()) {
        (StatusCode::BAD_REQUEST, axum::response::Html("<!doctype html><title>Bad Request (400)</title><h1>Bad Request (400)</h1>"))
            .into_response()
    } else {
        next.run(request).await
    };
    let headers = response.headers_mut();
    if api {
        headers.insert("cross-origin-resource-policy", HeaderValue::from_static("same-origin"));
    }
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    // 帶有一次性連結的頁面會自己設成 no-referrer。
    headers.entry(header::REFERRER_POLICY).or_insert(HeaderValue::from_static("same-origin"));
    headers.insert("cross-origin-opener-policy", HeaderValue::from_static("same-origin"));
    response
}

fn from_elsewhere(headers: &HeaderMap) -> bool {
    let is = |name: &str, value: &str| headers.get(name).is_some_and(|found| found == value);
    is("sec-fetch-site", "cross-site") || is("origin", "null")
}

/// 訪客的位址。Nginx 一定會覆寫 X-Hub-Client-IP；沒有經過 Nginx 時用連線的位址。
pub fn client_address(headers: &HeaderMap, peer: std::net::SocketAddr) -> String {
    headers
        .get("x-hub-client-ip")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .map_or_else(|| peer.ip().to_string(), str::to_string)
}

pub fn redirect(to: &str) -> Response {
    let mut response = empty(StatusCode::FOUND);
    // 網址裡的中文等字元要編碼才能放進標頭。
    let to: String = to
        .chars()
        .map(|c| {
            if c.is_ascii() && !c.is_ascii_control() {
                c.to_string()
            } else {
                percent_encoding::utf8_percent_encode(&c.to_string(), percent_encoding::NON_ALPHANUMERIC).to_string()
            }
        })
        .collect();
    response.headers_mut().insert(header::LOCATION, HeaderValue::from_str(&to).expect("已經編碼"));
    response
}

pub fn empty(status: StatusCode) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = status;
    response
}
