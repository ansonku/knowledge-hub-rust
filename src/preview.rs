//! 執行 HTML 文件：先取得 60 秒內只能用一次的網址，再由沙盒裡的框架打開。對應 documents/preview.py 與 htmlrun.py。

use axum::{
    extract::{ConnectInfo, FromRequest, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::FromRow;
use uuid::Uuid;

use crate::{
    App, django, documents, files,
    input::Body,
    site::Site,
    users::User,
    visit::{self, Visit},
    web::{self, Answer, Error, Id, Ids},
};

const POLICY: &str = "sandbox allow-scripts; default-src 'none'; script-src https: 'unsafe-inline'; style-src https: 'unsafe-inline'; \
    img-src https: data: blob:; font-src https: data:; media-src https: data: blob:; connect-src 'none'; form-action 'none'; \
    base-uri 'none'; object-src 'none'; frame-src 'none'; worker-src 'none'; frame-ancestors 'self'";

/// 訪客能不能執行：網站和文件的開關都要打開。在自己電腦上開發的例外不適用。
fn public_can_run(site: &Site, format: &str, html_mode: &str) -> bool {
    format == "html" && html_mode == "interactive" && site.html_run_enabled
}

fn digest(token: &str) -> String {
    django::hex(&Sha256::digest(token))
}

/// 給誰用：成員的票券記下是誰和當時的登入狀態；訪客的沒有名字。
async fn issue_ticket(app: &App, version: Uuid, user: Option<&User>, allow_historical: bool) -> Answer {
    let token = URL_SAFE_NO_PAD.encode(django::random_bytes::<32>());
    sqlx::query("DELETE FROM documents_previewticket WHERE expires_at <= now()").execute(&app.pool).await?;
    sqlx::query(
        "INSERT INTO documents_previewticket (digest, version_id, user_id, session_version, expires_at, allow_historical, public)
         VALUES ($1, $2, $3, $4, now() + interval '60 seconds', $5, $6)",
    )
    .bind(digest(&token))
    .bind(version)
    .bind(user.map(|user| user.id))
    .bind(user.map(|user| user.session_version))
    .bind(allow_historical)
    .bind(user.is_none())
    .execute(&app.pool)
    .await?;
    documents::created(json!({ "url": format!("/preview/{token}/") }))
}

/// 這位成員可以執行的 HTML 文件，回傳目前的版本。
async fn runnable(app: &App, visit: &Visit, document: Uuid) -> Result<Option<Uuid>, Error> {
    let found: Option<(Option<Uuid>, String)> =
        sqlx::query_as("SELECT current_version_id, html_mode FROM documents_document WHERE id = $1 AND format = 'html' AND NOT is_trashed")
            .bind(document)
            .fetch_optional(&app.pool)
            .await?;
    let (current, mode) = found.ok_or(Error::Missing("Document"))?;
    let site = Site::current(&app.pool).await?;
    if documents::can_run(app, &visit.headers, &site, "html", &mode) { Ok(current) } else { Err(Error::NoPage) }
}

/// 工作區：目前的版本。畫面上的版本過期時要先重新載入。
pub async fn issue(State(app): State<App>, visit: Visit, Id(document): Id, request: Request) -> Answer {
    let current = runnable(&app, &visit, document).await?;
    let Body(data) = Body::from_request(request, &app).await?;
    match current.filter(|current| data.get("version").and_then(|asked| asked.as_str()) == Some(&current.to_string())) {
        Some(version) => issue_ticket(&app, version, Some(&*visit.member()?), false).await,
        None => Err(Error::Status(StatusCode::CONFLICT, "文件已有新版本，請重新載入。".into())),
    }
}

/// 工作區：指定的版本，可以是舊的。
pub async fn issue_version(State(app): State<App>, visit: Visit, Ids(document, version): Ids) -> Answer {
    runnable(&app, &visit, document).await?;
    let found: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM documents_version WHERE id = $1 AND document_id = $2)")
        .bind(version)
        .bind(document)
        .fetch_one(&app.pool)
        .await?;
    if !found {
        return Err(Error::Missing("Version"));
    }
    issue_ticket(&app, version, Some(&*visit.member()?), true).await
}

/// 會員閱讀。
pub async fn run_reader(State(app): State<App>, visit: Visit, Id(document): Id) -> Answer {
    let version = runnable(&app, &visit, document).await?.ok_or(Error::NoPage)?;
    issue_ticket(&app, version, Some(&*visit.member()?), false).await
}

/// 訪客執行已公開的版本。
pub async fn run_public(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Id(document): Id,
) -> Answer {
    app.limits.html_runs.check(&web::client_address(&headers, peer)).map_err(Error::Throttled)?;
    let found: Option<(Uuid, String, String)> = sqlx::query_as(
        "SELECT p.version_id, d.format, d.html_mode FROM documents_articlepublication p JOIN documents_document d ON d.id = p.document_id
         WHERE d.id = $1 AND NOT d.is_trashed",
    )
    .bind(document)
    .fetch_optional(&app.pool)
    .await?;
    let (version, format, mode) = found.ok_or(Error::Missing("ArticlePublication"))?;
    if !public_can_run(&Site::current(&app.pool).await?, &format, &mode) {
        return Err(Error::NoPage);
    }
    issue_ticket(&app, version, None, false).await
}

#[derive(FromRow)]
struct Ticket {
    version_id: Uuid,
    user_id: Option<Uuid>,
    session_version: Option<i64>,
    allow_historical: bool,
    public: bool,
}

#[derive(FromRow)]
struct Target {
    document_id: Uuid,
    path: String,
    format: String,
    html_mode: String,
    is_trashed: bool,
    is_current: bool,
    is_published: bool,
}

/// 打開票券。所有開關都再檢查一次：關掉之後，已經拿到的票券也不能用。
async fn open(app: &App, headers: &HeaderMap, token: &str) -> Answer {
    if token.len() != 43 {
        return Err(Error::NoPage);
    }
    // 不論能不能看，票券都只能用一次。
    let ticket: Option<Ticket> = sqlx::query_as(
        "DELETE FROM documents_previewticket WHERE digest = $1 AND expires_at > now()
         RETURNING version_id, user_id, session_version, allow_historical, public",
    )
    .bind(digest(token))
    .fetch_optional(&app.pool)
    .await?;
    let ticket = ticket.ok_or(Error::NoPage)?;
    let target: Option<Target> = sqlx::query_as(
        "SELECT v.document_id, v.path, d.format, d.html_mode, d.is_trashed, coalesce(d.current_version_id = v.id, false) AS is_current,
            EXISTS (SELECT 1 FROM documents_articlepublication p WHERE p.document_id = d.id AND p.version_id = v.id) AS is_published
         FROM documents_version v JOIN documents_document d ON d.id = v.document_id WHERE v.id = $1",
    )
    .bind(ticket.version_id)
    .fetch_optional(&app.pool)
    .await?;
    let target = target.ok_or(Error::NoPage)?;
    let path = files::version_path(target.document_id, ticket.version_id);
    let site = Site::current(&app.pool).await?;
    let is_allowed = if target.is_trashed || target.path != path {
        false
    } else if ticket.public {
        target.is_published && public_can_run(&site, &target.format, &target.html_mode)
    } else {
        let user = match ticket.user_id {
            Some(id) => User::find(&app.pool, id).await?.filter(|user| user.is_active),
            None => None,
        };
        user.is_some_and(|user| Some(user.session_version) == ticket.session_version)
            && (ticket.allow_historical || target.is_current)
            && documents::can_run(app, headers, &site, &target.format, &target.html_mode)
    };
    if !is_allowed {
        return Err(Error::NoPage);
    }
    let mut response = files::send(&app.config.documents.join(path)).await?;
    for (name, value) in [
        ("content-type", "text/html; charset=utf-8"),
        ("content-security-policy", POLICY),
        ("content-disposition", "inline"),
        ("referrer-policy", "no-referrer"),
        ("x-robots-tag", "noindex, nofollow"),
        ("permissions-policy", "camera=(), microphone=(), geolocation=(), payment=(), fullscreen=()"),
    ] {
        response.headers_mut().insert(name, HeaderValue::from_static(value));
    }
    Ok(response)
}

/// `/preview/<票券>/`。只收 GET：其他方法不能用掉票券。
pub async fn show(State(app): State<App>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let token = parts.uri.path().trim_start_matches("/preview/").trim_end_matches('/').to_string();
    let is_slug = token.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
    let mut response = if !is_slug {
        return visit::missing(app, parts).await;
    } else if parts.method != Method::GET {
        let mut response = web::empty(StatusCode::METHOD_NOT_ALLOWED);
        response.headers_mut().insert(header::ALLOW, HeaderValue::from_static("GET"));
        response
    } else {
        match open(&app, &parts.headers, &token).await {
            Ok(response) => response,
            Err(Error::NoPage) => return visit::missing(app, parts).await,
            Err(error) => error.into_response(),
        }
    };
    web::forbid_cache(&mut response);
    response
}
