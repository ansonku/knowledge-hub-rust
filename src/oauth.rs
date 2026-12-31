//! 工具登入：OAuth 2.1 加 PKCE。對應 linkbooks/oauth.py、clipper/oauth.py 和 allauth 的 provider。
//! 連結本的 AI 工具和網頁剪藏的擴充功能各有自己的同意頁，換權杖和撤銷共用同一個網址。
//! 只有工具需要的部分：同意頁、換權杖、撤銷，以及兩份說明網址在哪裡的文件。

use std::{collections::HashMap, net::SocketAddr};

use axum::{
    Json,
    body::to_bytes,
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use minijinja::context;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgConnection};
use uuid::Uuid;

use crate::{
    App, accounts, clipper,
    comments::address_key,
    connections::{self, BOOKS, CLIPS, DAYS, DEFAULT_DAYS, Kind, MOST, Tool, Wanted},
    django::{self, Signer},
    input, linkbook_api, mfa, pages,
    users::{Role, User},
    visit::Visit,
    web::{self, Answer, Error, Query, redirect},
};

const AUTHORIZE: &str = "/identity/o/authorize";
const AUTHORIZE_CLIP: &str = "/identity/clip/authorize";
const MOST_BYTES: usize = 2_621_440;
const CODE_SECONDS: i64 = 300;
const ACCESS_SECONDS: i64 = 3600;

/// 這個請求看到的網站網址加上路徑。
pub fn absolute(app: &App, headers: &HeaderMap, path: &str) -> String {
    let text = |name: &str| headers.get(name).and_then(|value| value.to_str().ok()).unwrap_or("");
    let scheme = if app.config.is_https() && text("x-forwarded-proto") == "https" { "https" } else { "http" };
    format!("{scheme}://{}{path}", text("host"))
}

pub fn endpoint_url(app: &App, headers: &HeaderMap) -> String {
    absolute(app, headers, "/api/connect/mcp")
}

/// Python 的 urlencode()。
fn encode<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    const KEEP: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');
    let quote = |text: &str| utf8_percent_encode(text, KEEP).to_string().replace("%20", "+");
    pairs.into_iter().map(|(name, value)| format!("{}={}", quote(name), quote(value))).collect::<Vec<_>>().join("&")
}

fn only(allow: &'static str) -> Response {
    let mut response = web::empty(StatusCode::METHOD_NOT_ALLOWED);
    response.headers_mut().insert(header::ALLOW, HeaderValue::from_static(allow));
    response
}

// ---- 網址在哪裡 ------------------------------------------------------------------------------

pub async fn protected_resource(State(app): State<App>, method: Method, headers: HeaderMap) -> Response {
    if method != Method::GET {
        // 會修改資料的方法先被 CSRF 檢查擋下。
        return if method.is_safe() { only("GET") } else { forbidden() };
    }
    Json(json!({
        "resource": endpoint_url(&app, &headers), "authorization_servers": [absolute(&app, &headers, "")], "scopes_supported": [BOOKS.scope],
        "bearer_methods_supported": ["header"], "resource_name": "Knowledge Hub",
    }))
    .into_response()
}

pub async fn server_metadata(State(app): State<App>, method: Method, headers: HeaderMap) -> Response {
    if method != Method::GET {
        // 會修改資料的方法先被 CSRF 檢查擋下。
        return if method.is_safe() { only("GET") } else { forbidden() };
    }
    let at = |path| absolute(&app, &headers, path);
    Json(json!({
        "issuer": at(""), "authorization_endpoint": at(AUTHORIZE), "token_endpoint": at("/identity/o/api/token"),
        "revocation_endpoint": at("/identity/o/api/revoke"), "scopes_supported": [BOOKS.scope], "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"], "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"], "revocation_endpoint_auth_methods_supported": ["none"],
    }))
    .into_response()
}

// ---- 權杖 ----------------------------------------------------------------------------------

#[derive(FromRow)]
pub struct Token {
    id: i64,
    pub client_id: Option<String>,
    pub user_id: Option<Uuid>,
    data: Option<Value>,
    scopes: String,
}

fn hash(value: &str) -> String {
    django::hex(&Sha256::digest(value.as_bytes()))
}

impl Token {
    /// `kind`：ac 授權碼、at 存取權杖、rt 更新權杖。
    async fn find(db: &mut PgConnection, kind: &str, value: &str) -> sqlx::Result<Option<Token>> {
        sqlx::query_as(
            "SELECT id, client_id, user_id, data, scopes FROM allauth_idp_oidc_token
             WHERE type = $1 AND hash = $2 AND (expires_at IS NULL OR expires_at > now()) FOR UPDATE",
        )
        .bind(kind)
        .bind(hash(value))
        .fetch_optional(db)
        .await
    }

    fn text(&self, name: &str) -> &str {
        self.data.as_ref().and_then(|data| data[name].as_str()).unwrap_or("")
    }

    fn resources(&self) -> Vec<String> {
        let list = self.data.as_ref().and_then(|data| data["resources"].as_array());
        list.map(|list| list.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
    }

    fn allows(&self, kind: &Kind) -> bool {
        self.scopes.lines().any(|scope| scope.trim() == kind.scope)
    }

    async fn tool(&self, kind: &Kind, db: &mut PgConnection) -> sqlx::Result<Option<Tool>> {
        let (Some(client), Some(user)) = (&self.client_id, self.user_id) else { return Ok(None) };
        Tool::live(kind, db, client, user, self.text("grant_id")).await
    }
}

/// 請求帶來的存取權杖，可以用在這種連線的才算。
async fn token_of(kind: &Kind, headers: &HeaderMap, db: &mut PgConnection) -> sqlx::Result<Option<Token>> {
    let given = headers.get(header::AUTHORIZATION).and_then(|value| value.to_str().ok()).unwrap_or("");
    let Some((scheme, value)) = given.split_once(' ') else { return Ok(None) };
    if !scheme.eq_ignore_ascii_case("bearer") || value.is_empty() {
        return Ok(None);
    }
    Ok(Token::find(db, "at", value.trim()).await?.filter(|token| token.allows(kind)))
}

/// AI 工具的連線；權杖是發給別的網址用的就不算。
pub async fn tool_of(app: &App, headers: &HeaderMap, db: &mut PgConnection) -> sqlx::Result<Option<Tool>> {
    let Some(token) = token_of(&BOOKS, headers, db).await? else { return Ok(None) };
    let resources = token.resources();
    if resources.is_empty() || resources.contains(&endpoint_url(app, headers)) { token.tool(&BOOKS, db).await } else { Ok(None) }
}

/// 擴充功能的連線。
pub async fn clipper_of(headers: &HeaderMap, db: &mut PgConnection) -> sqlx::Result<Option<Tool>> {
    match token_of(&CLIPS, headers, db).await? {
        Some(token) => token.tool(&CLIPS, db).await,
        None => Ok(None),
    }
}

struct NewToken<'a> {
    kind: &'a str,
    value: &'a str,
    client: &'a str,
    user: Uuid,
    data: Value,
    scopes: &'a [String],
    seconds: Option<i64>,
}

async fn store(db: &mut PgConnection, token: NewToken<'_>) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO allauth_idp_oidc_token (type, hash, client_id, user_id, data, created_at, expires_at, scopes)
         VALUES ($1, $2, $3, $4, $5, clock_timestamp(), clock_timestamp() + make_interval(secs => $6), $7)",
    )
    .bind(token.kind)
    .bind(hash(token.value))
    .bind(token.client)
    .bind(token.user)
    .bind(token.data)
    .bind(token.seconds.map(|seconds| seconds as f64))
    .bind(token.scopes.join("\n"))
    .execute(db)
    .await?;
    Ok(())
}

// ---- 同意頁 ---------------------------------------------------------------------------------

async fn refusal(visit: &Visit, status: StatusCode, title: &str, text: &str, link: Option<[&'static str; 2]>) -> Answer {
    pages::show(visit, status, "linkbooks/connect_refused.html", context! { title, text, link }).await
}

#[derive(FromRow)]
struct Client {
    redirect_uris: String,
    scopes: String,
    default_scopes: String,
    response_types: String,
}

fn lines(text: &str) -> Vec<String> {
    text.split('\n').map(str::trim).filter(|line| !line.is_empty()).map(str::to_string).collect()
}

async fn client(app: &App, kind: &Kind, id: &str) -> sqlx::Result<Option<Client>> {
    if !kind.knows(id) {
        return Ok(None);
    }
    sqlx::query_as(
        "SELECT redirect_uris, scopes, default_scopes, response_types FROM allauth_idp_oidc_client WHERE id = $1 AND type = 'public'",
    )
    .bind(id)
    .fetch_optional(&app.pool)
    .await
}

/// 工具的要求不對：在這裡說明，或帶著原因回到工具。
enum Mistake {
    Here(String),
    Back(String),
}

/// 檢查工具的要求，回傳要簽章後放進表單的內容。順序和 oauthlib 相同。
fn read_request(query: &Query, client: &Client, endpoint: &str) -> Result<Value, Mistake> {
    for name in ["client_id", "response_type", "redirect_uri", "scope", "state"] {
        if query.pairs().filter(|(key, _)| *key == name).count() > 1 {
            return Err(Mistake::Here(format!("Duplicate {name} parameter.")));
        }
    }
    let back = |error: &str, description: &str| {
        let mut pairs = vec![("error", error)];
        pairs.extend(Some(("error_description", description)).filter(|(_, text)| !text.is_empty()));
        pairs.extend(query.get("state").filter(|state| !state.is_empty()).map(|state| ("state", state)));
        let mark = if query.get("response_mode") == Some("fragment") { '#' } else { '?' };
        Err(Mistake::Back(format!("{}{mark}{}", query.text("redirect_uri"), encode(pairs))))
    };
    let (challenge, method, kind) = (query.get("code_challenge"), query.get("code_challenge_method"), query.get("response_type"));
    if challenge.is_some() && method != Some("S256") {
        return back("invalid_request", "Transform algorithm not supported.");
    }
    match kind {
        None => return back("invalid_request", "Missing response_type parameter."),
        Some(kind) if !lines(&client.response_types).iter().any(|known| known == kind) => {
            let is_known = kind == "none" || kind.contains("code") || ["token", "id_token", "id_token token"].contains(&kind);
            return back(if is_known { "unauthorized_client" } else { "unsupported_response_type" }, "");
        }
        Some(_) if challenge.is_none() => return back("invalid_request", "Code challenge required."),
        Some(_) => {}
    }
    let scopes: Vec<String> = match query.get("scope") {
        Some(scope) => scope.trim().split(' ').map(str::to_string).collect(),
        None => lines(&client.default_scopes),
    };
    let known = lines(&client.scopes);
    if scopes.iter().any(|scope| !known.contains(scope)) {
        return back("invalid_scope", "");
    }
    let resources: Vec<&str> = query.pairs().filter(|(name, _)| *name == "resource").map(|(_, value)| value).collect();
    if resources.iter().any(|resource| *resource != endpoint) {
        return Err(Mistake::Here(String::new()));
    }
    Ok(json!([scopes, {
        "code_challenge": challenge, "code_challenge_method": method, "client_id": query.text("client_id"),
        "redirect_uri": query.text("redirect_uri"), "response_type": kind, "state": query.get("state"), "resources": resources,
    }]))
}

/// 表單上填的內容。
struct Filled {
    request: String,
    scopes: Vec<String>,
    connection: String,
    name: String,
    books: Vec<String>,
    default_book: String,
    days: String,
}

pub async fn authorize(visit: Visit) -> Answer {
    consent(&visit, &BOOKS).await
}

pub async fn authorize_clip(visit: Visit) -> Answer {
    consent(&visit, &CLIPS).await
}

/// 現在還不能允許任何工具的原因。
async fn not_ready(app: &App, kind: &Kind) -> sqlx::Result<Option<&'static str>> {
    if !kind.has_books {
        return Ok((!clipper::is_enabled(app).await?).then_some("網頁剪藏目前是關閉的，請先到系統管理打開。"));
    }
    if !linkbook_api::is_enabled(app).await? {
        return Ok(Some("連結本目前是關閉的，請先到系統管理打開。"));
    }
    let has_none = connections::books(&mut *app.pool.acquire().await?).await?.is_empty();
    Ok(has_none.then_some("還沒有連結本。請先建立一本，再回到終端機重新執行登入指令。"))
}

async fn consent(visit: &Visit, kind: &Kind) -> Answer {
    let user = accounts::required(visit)?;
    if user.role != Role::Admin {
        return pages::missing(visit).await;
    }
    let app = &visit.app;
    const NOT_YET: &str = "還不能連接";
    if user.must_set_up_mfa(&app.pool).await? {
        let text = "管理員需要先開啟雙因素驗證，才能使用管理功能。";
        return refusal(visit, StatusCode::FORBIDDEN, NOT_YET, text, Some(["/accounts/2fa/", "設定雙因素驗證"])).await;
    }
    if let Some(why) = not_ready(app, kind).await? {
        return refusal(visit, StatusCode::FORBIDDEN, NOT_YET, why, None).await;
    }
    let query = visit.query();
    let prompts: Vec<&str> = query.text("prompt").split_whitespace().collect();
    let mut asked = None;
    if visit.is_post() {
        if !app.limits.connect.consent.allows(&address_key(&visit.address)) {
            return refusal(visit, StatusCode::TOO_MANY_REQUESTS, "請稍後再試", "嘗試次數太多，請稍後再試。", None).await;
        }
    } else {
        const REFUSED: &str = "不能連接";
        asked = client(app, kind, query.text("client_id"))
            .await?
            .filter(|client| query.get("redirect_uri").is_some_and(|uri| lines(&client.redirect_uris).iter().any(|known| known == uri)));
        if asked.is_none() {
            let text = if kind.has_books {
                "這個工具沒有登記在這個網站，或指令裡的埠號改過。請從個人設定複製指令，再試一次。"
            } else {
                "這個擴充功能沒有登記在這個網站。請從個人設定重新下載，再試一次。"
            };
            return refusal(visit, StatusCode::BAD_REQUEST, REFUSED, text, None).await;
        }
        if prompts.contains(&"none") {
            return refusal(visit, StatusCode::BAD_REQUEST, REFUSED, "連接一定要由你在這個頁面按「允許」。", None).await;
        }
    }
    let mut response = match visit.method {
        Method::POST => submit(visit, kind, &user).await?,
        Method::GET | Method::HEAD => {
            let Some(client) = asked else { return Err(Error::Broken("沒有用戶端")) };
            if prompts.contains(&"login") {
                sign_in_again(visit, kind, &user, &query).await?
            } else {
                ask(visit, kind, &user, &query, &client).await?
            }
        }
        // allauth 把 PUT 當成 POST；它不讀 PUT 的表單，所以裡面沒有內容。
        Method::PUT => redirect(&format!("{AUTHORIZE}?")),
        _ => {
            let mut response = only("GET, POST, PUT, HEAD, OPTIONS");
            if visit.method == Method::OPTIONS {
                *response.status_mut() = StatusCode::OK;
            }
            response
        }
    };
    response.headers_mut().insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    Ok(response)
}

/// 工具要求再登入一次：先確認身分，再回到這裡。
async fn sign_in_again(visit: &Visit, kind: &Kind, user: &User, query: &Query) -> Answer {
    let page = accounts::confirm_page(visit, user).await?;
    let left: Vec<&str> = query.text("prompt").split_whitespace().filter(|prompt| *prompt != "login").collect();
    let left = left.join(" ");
    let pairs =
        query.pairs().filter(|(name, _)| *name != "prompt").chain(Some(("prompt", left.as_str())).filter(|(_, left)| !left.is_empty()));
    let next = format!("{}?{}", if kind.has_books { AUTHORIZE } else { AUTHORIZE_CLIP }, encode(pairs));
    Ok(redirect(&format!("{page}?{}", encode([("next", next.as_str())]))))
}

async fn ask(visit: &Visit, kind: &Kind, user: &User, query: &Query, client: &Client) -> Answer {
    let request = match read_request(query, client, &endpoint_url(&visit.app, &visit.headers)) {
        Ok(request) => request,
        Err(Mistake::Back(to)) => return Ok(redirect(&to)),
        Err(Mistake::Here(text)) => return pages::page(visit, "linkbooks/connect_error.html", context! { text }).await,
    };
    let books = connections::books(&mut *visit.app.pool.acquire().await?).await?;
    let only = if let [(id, _)] = books.as_slice() { id.to_string() } else { String::new() };
    let filled = Filled {
        request: Signer::trust(&visit.app.config.secret_key).dump(&request, false),
        scopes: request[0].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect(),
        connection: String::new(),
        name: String::new(),
        books: Some(only.clone()).filter(|only| !only.is_empty()).into_iter().collect(),
        default_book: only,
        days: DEFAULT_DAYS.to_string(),
    };
    form(visit, kind, user, request[1]["client_id"].as_str().unwrap_or(""), &filled, &HashMap::new()).await
}

type Problems = HashMap<&'static str, Vec<String>>;

async fn form(visit: &Visit, kind: &Kind, user: &User, client: &str, filled: &Filled, problems: &Problems) -> Answer {
    let mut db = visit.app.pool.acquire().await?;
    let books = connections::books(&mut db).await?;
    let tools: Vec<Tool> = Tool::of(kind, &mut db, user.id).await?.into_iter().filter(|tool| tool.client == client).collect();
    let room = connections::has_room(kind, &mut db, user.id).await?;
    drop(db);
    let errors = |name: &str, attributes: &str| {
        let list = problems.get(name).map(Vec::as_slice).unwrap_or(&[]);
        context! { errors_html => pages::html(pages::error_list(list, attributes)) }
    };
    let field = |name: &str| errors(name, &format!("\" id=\"id_{name}_error\""));
    let hidden = |name: &str, value: &str, id: &str| {
        format!("<input type=\"hidden\" name=\"{name}\" value=\"{}\" id=\"{id}\">", pages::escape(value))
    };
    let scopes = filled.scopes.iter().enumerate().map(|(at, scope)| hidden("scopes", scope, &format!("id_scopes_{at}")));
    let choices = DAYS.map(|days| {
        let selected = if days.to_string() == filled.days { " selected" } else { "" };
        format!("  <option value=\"{days}\"{selected}>{days} 天</option>\n")
    });
    let wrong = if problems.contains_key("days") { " aria-invalid=\"true\" aria-describedby=\"id_days_error\"" } else { "" };
    let rows = tools.iter().map(|tool| {
        context! {
            id => tool.id.to_string(), name => tool.name.clone(), state => tool.state(), chosen => tool.id.to_string() == filled.connection,
            books => tool.books.iter().map(Uuid::to_string).collect::<Vec<_>>().join(" "),
            default => tool.default_book_id.map(|id| id.to_string()).unwrap_or_default(),
        }
    });
    let shelf = books.iter().map(|(id, title)| {
        let id = id.to_string();
        context! { title, ticked => filled.books.contains(&id), default => filled.default_book == id, id }
    });
    let page = context! {
        tool => kind.tool_name(client), room, max => MOST, new_connection => filled.connection.is_empty(),
        has_mfa => user.totp(&visit.app.pool).await?.is_some(),
        form => context! {
            request => context! { html => pages::html(hidden("request", &filled.request, "id_request")) },
            scopes => context! { html => pages::html(scopes.collect::<Vec<_>>().join("\n")) },
            non_field_errors => pages::html(pages::error_list(problems.get("").map(Vec::as_slice).unwrap_or(&[]), " nonfield\"")),
            connection => field("connection"),
            name => context! { value => filled.name.clone(), ..field("name") },
            books => field("books"),
            default_book => field("default_book"),
            days => context! {
                html => pages::html(format!("<select name=\"days\"{wrong} id=\"id_days\">\n{}</select>", choices.join("\n"))), ..field("days")
            },
            otp => field("otp"),
            password => field("password"),
            rows => !tools.is_empty(),
            rows_shown => rows.collect::<Vec<_>>(),
            books_shown => shelf.collect::<Vec<_>>(),
        },
    };
    pages::page(visit, if kind.has_books { "linkbooks/connect.html" } else { "clipper/connect.html" }, page).await
}

fn forbidden() -> Response {
    (StatusCode::FORBIDDEN, axum::response::Html("<!doctype html><title>403 Forbidden</title><h1>403 Forbidden</h1>")).into_response()
}

/// 文字欄位：太長或含有空字元時記下錯誤。
fn check_text(problems: &mut Problems, name: &'static str, value: &str, most: usize) {
    let length = value.chars().count();
    let mut list = Vec::new();
    if length > most {
        list.push(format!("請確認這個值至多包含 {most} 個字 (目前為 {length} 個字)。"));
    }
    if value.contains('\0') {
        list.push("不允許空（null）字元。".into());
    }
    if !list.is_empty() {
        problems.insert(name, list);
    }
}

async fn submit(visit: &Visit, kind: &Kind, user: &User) -> Answer {
    let app = &visit.app;
    let sent = visit.form();
    if sent.text("request").is_empty() {
        return Ok(redirect(&format!("{AUTHORIZE}?{}", encode(sent.pairs()))));
    }
    let Some(request) = Signer::trust(&app.config.secret_key).load(sent.text("request"), None) else { return Ok(forbidden()) };
    let (Some(client), Some(back)) = (request[1]["client_id"].as_str(), request[1]["redirect_uri"].as_str()) else {
        return Ok(forbidden());
    };
    let state = request[1]["state"].as_str().filter(|state| !state.is_empty()).map(|state| ("state", state));
    if sent.get("action") != Some("grant") {
        return Ok(redirect(&format!("{back}?{}", encode([("error", "access_denied")].into_iter().chain(state)))));
    }
    if !kind.knows(client) {
        // 表單是另一種連線的同意頁給的。
        return pages::missing(visit).await;
    }
    let all = |name: &str| sent.pairs().filter(|(key, _)| *key == name).map(|(_, value)| value.to_string()).collect::<Vec<_>>();
    let filled = Filled {
        request: sent.text("request").into(),
        scopes: all("scopes"),
        connection: sent.text("connection").into(),
        name: sent.text("name").into(),
        books: all("books"),
        default_book: sent.text("default_book").into(),
        days: sent.text("days").into(),
    };
    let asked: Vec<String> = request[0].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
    let mut db = app.pool.acquire().await?;
    let (open, tools) = (connections::books(&mut db).await?, Tool::of(kind, &mut db, user.id).await?);
    let is_open = |id: &Uuid| open.iter().any(|(book, _)| book == id);
    let not_a_choice = |value: &str| vec![format!("請選擇有效的選項, {value} 不是一個可用的選項。")];
    let not_an_id = |value: &str| vec![format!("“{value}” 不是有效的 UUID。")];
    let mut problems = Problems::new();

    let tool = tools.iter().find(|tool| tool.client == client && tool.id.to_string() == filled.connection).map(|tool| tool.id);
    if tool.is_none() && !filled.connection.is_empty() {
        problems.insert("connection", not_a_choice(&filled.connection));
    }
    check_text(&mut problems, "name", filled.name.trim(), 40);
    let (mut books, mut default_book) = (Vec::new(), None);
    if kind.has_books {
        if filled.books.is_empty() {
            problems.insert("books", vec!["請至少勾選一本連結本。".into()]);
        }
        for value in &filled.books {
            match input::python_id(value) {
                Some(id) if is_open(&id) => books.push(id),
                Some(_) => drop(problems.entry("books").or_insert_with(|| not_a_choice(value))),
                None => drop(problems.insert("books", not_an_id(value))),
            }
        }
        default_book = input::python_id(&filled.default_book).filter(is_open);
        if default_book.is_none() {
            let problem = match filled.default_book.as_str() {
                "" => vec!["請選一本預設的連結本。".into()],
                value if input::python_id(value).is_none() => not_an_id(value),
                _ => vec!["選擇有效的選項： 此選擇不在可用的選項中。".into()],
            };
            problems.insert("default_book", problem);
        }
    }
    let days = DAYS.into_iter().find(|days| days.to_string() == filled.days);
    if days.is_none() {
        problems.insert("days", if filled.days.is_empty() { vec!["此為必需欄位。".into()] } else { not_a_choice(&filled.days) });
    }
    let (otp, password) = (sent.text("otp").trim(), sent.text("password"));
    check_text(&mut problems, "otp", otp, 20);
    check_text(&mut problems, "password", password, 512);
    if filled.scopes.is_empty() || filled.scopes.iter().any(|scope| !asked.contains(scope)) {
        problems.insert("scopes", Vec::new());
    }
    let (Some(days), true) = (days, problems.is_empty()) else {
        drop(db);
        return form(visit, kind, user, client, &filled, &problems).await;
    };
    let wanted = Wanted { tool, name: filled.name.trim().into(), books, default_book };
    if let Err(error) = connections::check_allowed(kind, &mut db, user.id, client, &wanted).await {
        let (name, text) = first_problem(error)?;
        problems.insert(name, vec![text]);
        drop(db);
        return form(visit, kind, user, client, &filled, &problems).await;
    }
    drop(db);
    // 驗證碼只能用一次，所以最後才檢查。
    if let Err(refused) = mfa::confirm(visit, user, otp, password).await? {
        let name = if user.totp(&app.pool).await?.is_some() { "otp" } else { "password" };
        problems.insert(name, vec![refused.text().into()]);
        return form(visit, kind, user, client, &filled, &problems).await;
    }

    let (code, grant) = (django::random_key(30), Uuid::new_v4().simple().to_string());
    let mut db = app.pool.begin().await?;
    if let Err(error) = connections::allow(kind, &mut db, user.id, client, &wanted, days, &grant).await {
        // 檢查之後在另一個視窗有變動。
        let (_, text) = first_problem(error)?;
        db.rollback().await?;
        problems.insert("", vec![text]);
        return form(visit, kind, user, client, &filled, &problems).await;
    }
    let mut data =
        json!({ "claims": null, "claimed": false, "grant_id": grant, "redirect_uri": back, "resources": request[1]["resources"] });
    if let Some(challenge) = request[1]["code_challenge"].as_str().filter(|challenge| !challenge.is_empty()) {
        data["pkce"] = json!({ "code_challenge": challenge, "code_challenge_method": request[1]["code_challenge_method"] });
    }
    let token = NewToken { kind: "ac", value: &code, client, user: user.id, data, scopes: &filled.scopes, seconds: Some(CODE_SECONDS) };
    store(&mut db, token).await?;
    db.commit().await?;
    Ok(redirect(&format!("{back}?{}", encode([("code", code.as_str())].into_iter().chain(state)))))
}

/// 檢查失敗的欄位和說明；其他錯誤照樣往外傳。
fn first_problem(error: Error) -> Result<(&'static str, String), Error> {
    let Error::Invalid(detail) = &error else { return Err(error) };
    let Some((name, text)) = detail.as_object().and_then(|detail| detail.iter().next()) else { return Err(error) };
    let name = ["connection", "name", "books", "default_book"].into_iter().find(|known| known == name).unwrap_or("");
    Ok((name, text.as_str().unwrap_or("").to_string()))
}

// ---- 換權杖和撤銷 ----------------------------------------------------------------------------

/// 錯誤的狀態、代號和說明。
struct Failure(StatusCode, &'static str, &'static str);

const BAD: StatusCode = StatusCode::BAD_REQUEST;
const WRONG_CLIENT: Failure = Failure(StatusCode::UNAUTHORIZED, "invalid_client", "");
const WRONG_GRANT: Failure = Failure(BAD, "invalid_grant", "");
const WITH_QUERY: Failure = Failure(BAD, "invalid_request", "URL query parameters are not allowed");

fn problem(status: StatusCode, error: &str) -> Response {
    let mut response = web::reply(status, json!({ "error": error }));
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// 用戶端或授權不對時的回應，格式和 oauthlib 相同。
fn failed(failure: Failure, state: Option<&str>) -> Response {
    let Failure(status, error, description) = failure;
    let mut body = json!({ "error": error });
    if !description.is_empty() {
        body["error_description"] = json!(description);
    }
    if let Some(state) = state.filter(|state| !state.is_empty()) {
        body["state"] = json!(state);
    }
    let mut response = (status, Json(body)).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    if status == StatusCode::UNAUTHORIZED {
        headers.insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer error=\"invalid_client\""));
    }
    response
}

/// 工具送來的表單；第二個值是網址有沒有帶查詢參數。
async fn read_form(app: &App, request: Request) -> Result<(Query, bool, HeaderMap), Response> {
    if request.method() != Method::POST {
        return Err(only("POST"));
    }
    let peer = request.extensions().get::<ConnectInfo<SocketAddr>>().map(|info| info.0);
    let address = peer.map(|peer| web::client_address(request.headers(), peer)).unwrap_or_default();
    if !app.limits.connect.token.allows(&address_key(&address)) {
        return Err(problem(StatusCode::TOO_MANY_REQUESTS, "temporarily_unavailable"));
    }
    let has_query = request.uri().query().is_some_and(|query| !query.is_empty());
    let headers = request.headers().clone();
    let is_form = headers
        .get(header::CONTENT_TYPE)
        .and_then(|kind| kind.to_str().ok())
        .is_some_and(|kind| kind.starts_with("application/x-www-form-urlencoded"));
    let Ok(body) = to_bytes(request.into_body(), MOST_BYTES).await else { return Err(web::empty(BAD)) };
    Ok((Query::of(is_form.then(|| std::str::from_utf8(&body).ok()).flatten()), has_query, headers))
}

/// 公開的用戶端只要說自己是誰；送了密碼就一定不對。
fn is_client(form: &Query) -> bool {
    [&BOOKS, &CLIPS].iter().any(|kind| kind.knows(form.text("client_id"))) && form.text("client_secret").is_empty()
}

pub async fn token(State(app): State<App>, request: Request) -> Answer {
    let (form, has_query, headers) = read_form(&app, request).await?;
    let (field, kind) = match form.text("grant_type") {
        "authorization_code" => ("code", "ac"),
        "refresh_token" => ("refresh_token", "rt"),
        _ => return Ok(problem(BAD, "unsupported_grant_type")),
    };
    let mut db = app.pool.begin().await?;
    let Some(given) = Token::find(&mut db, kind, form.text(field)).await? else { return Ok(problem(BAD, "invalid_grant")) };
    // 連線還有效才行；換新權杖不會讓連線用得更久。
    let tool = match given.tool(&BOOKS, &mut db).await? {
        None if given.allows(&CLIPS) => given.tool(&CLIPS, &mut db).await?,
        found => found,
    };
    let Some(tool) = tool else { return Ok(problem(BAD, "invalid_grant")) };
    let wanted: Vec<String> = form.pairs().filter(|(name, _)| *name == "resource").map(|(_, value)| value.to_string()).collect();
    if wanted.iter().any(|resource| *resource != endpoint_url(&app, &headers)) {
        return Ok(problem(BAD, "invalid_target"));
    }
    let response = match exchange(&mut db, &form, has_query, &given, &tool, wanted).await? {
        Ok(body) => {
            let mut response = Json(body).into_response();
            response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response.headers_mut().insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
            response
        }
        Err(failure) => failed(failure, form.get("state")),
    };
    // 拒絕時也要存：重複使用的授權碼會撤銷已經發出的權杖。
    sqlx::query("DELETE FROM allauth_idp_oidc_token WHERE user_id = $1 AND expires_at < now()")
        .bind(tool.user_id)
        .execute(&mut *db)
        .await?;
    db.commit().await?;
    Ok(response)
}

async fn exchange(
    db: &mut PgConnection,
    form: &Query,
    has_query: bool,
    given: &Token,
    tool: &Tool,
    wanted: Vec<String>,
) -> sqlx::Result<Result<Value, Failure>> {
    if has_query {
        return Ok(Err(WITH_QUERY));
    }
    if !is_client(form) {
        return Ok(Err(WRONG_CLIENT));
    }
    // 發給另一個用戶端的不能拿來用。
    if form.text("client_id") != tool.client {
        return Ok(Err(WRONG_GRANT));
    }
    let mut scopes = lines(&given.scopes);
    if form.text("grant_type") == "authorization_code" {
        let missing = |text| Ok(Err(Failure(BAD, "invalid_request", text)));
        let Some(verifier) = form.get("code_verifier") else { return missing("Code verifier required.") };
        let challenge = given.data.as_ref().and_then(|data| data["pkce"]["code_challenge"].as_str());
        let Some(challenge) = challenge else { return Ok(Err(Failure(BAD, "invalid_grant", "Challenge not found"))) };
        if !django::same(&URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())), challenge) {
            return Ok(Err(WRONG_GRANT));
        }
        match form.get("redirect_uri") {
            None => return missing("Missing redirect URI."),
            Some(uri) if uri != given.text("redirect_uri") => return missing("Mismatching redirect URI."),
            Some(_) => {}
        }
        // 授權碼只能用一次；再用一次就撤銷已經發出的權杖。
        let is_first = given.data.as_ref().is_some_and(|data| data["claimed"] == false);
        sqlx::query(
            "UPDATE allauth_idp_oidc_token SET data = data || $2,
                expires_at = CASE WHEN $3 THEN clock_timestamp() + make_interval(secs => $4) ELSE expires_at END WHERE id = $1",
        )
        .bind(given.id)
        .bind(if is_first { json!({ "claimed": true }) } else { json!({ "claimed": true, "reused": true }) })
        .bind(is_first)
        .bind(CODE_SECONDS as f64)
        .execute(&mut *db)
        .await?;
        if !is_first {
            sqlx::query("DELETE FROM allauth_idp_oidc_token WHERE type IN ('at', 'rt') AND data->>'grant_id' = $1")
                .bind(&tool.grant_id)
                .execute(&mut *db)
                .await?;
            return Ok(Err(WRONG_GRANT));
        }
    } else {
        if let Some(scope) = form.get("scope").filter(|scope| !scope.is_empty()) {
            let asked: Vec<String> = scope.trim().split(' ').map(str::to_string).collect();
            if asked.iter().any(|scope| !scopes.contains(scope)) {
                return Ok(Err(Failure(BAD, "invalid_scope", "")));
            }
            scopes = asked;
        }
        // 每次都換新的更新權杖，舊的不能再用。
        sqlx::query("DELETE FROM allauth_idp_oidc_token WHERE id = $1").bind(given.id).execute(&mut *db).await?;
    }
    let granted = given.resources();
    if !granted.is_empty() && wanted.iter().any(|resource| !granted.contains(resource)) {
        return Ok(Err(Failure(BAD, "invalid_target", "The requested resource is invalid, missing, unknown, or malformed.")));
    }
    let data = |resources: &[String]| {
        let mut data = json!({ "grant_id": tool.grant_id });
        if !resources.is_empty() {
            data["resources"] = json!(resources);
        }
        data
    };
    let new_value = || URL_SAFE_NO_PAD.encode(django::random_bytes::<64>());
    let (access, refresh) = (new_value(), new_value());
    let common =
        |kind, value, data, seconds| NewToken { kind, value, client: &tool.client, user: tool.user_id, data, scopes: &scopes, seconds };
    store(db, common("rt", &refresh, data(&granted), None)).await?;
    store(db, common("at", &access, data(if wanted.is_empty() { &granted } else { &wanted }), Some(ACCESS_SECONDS))).await?;
    Ok(Ok(json!({
        "access_token": access, "expires_in": ACCESS_SECONDS, "token_type": "Bearer", "scope": scopes.join(" "), "refresh_token": refresh,
    })))
}

pub async fn revoke(State(app): State<App>, request: Request) -> Answer {
    let (form, has_query, _) = read_form(&app, request).await?;
    let failure = match () {
        _ if has_query => Some(WITH_QUERY),
        _ if form.text("token").is_empty() => Some(Failure(BAD, "invalid_request", "Missing token parameter.")),
        _ if !is_client(&form) => Some(WRONG_CLIENT),
        _ => None,
    };
    if let Some(failure) = failure {
        return Ok(failed(failure, form.get("state")));
    }
    let kinds = match form.text("token_type_hint") {
        "access_token" => vec!["at"],
        "refresh_token" => vec!["rt"],
        _ => vec!["at", "rt"],
    };
    let mut db = app.pool.begin().await?;
    let gone: Vec<(String, Option<String>)> = sqlx::query_as(
        "DELETE FROM allauth_idp_oidc_token WHERE hash = $1 AND client_id = $2 AND type = ANY($3) RETURNING type, data->>'grant_id'",
    )
    .bind(hash(form.text("token")))
    .bind(form.text("client_id"))
    .bind(kinds)
    .fetch_all(&mut *db)
    .await?;
    for (_, grant) in gone.into_iter().filter(|(kind, _)| kind == "rt") {
        sqlx::query("DELETE FROM allauth_idp_oidc_token WHERE type = 'at' AND data->>'grant_id' = $1")
            .bind(grant)
            .execute(&mut *db)
            .await?;
    }
    db.commit().await?;
    Ok(web::empty(StatusCode::OK))
}
