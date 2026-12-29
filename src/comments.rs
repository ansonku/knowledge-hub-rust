//! 公開站的留言：讀取、送出、收回。對應 comments/services.py、guard.py 與 api.py。
//! 改變一串留言之前一律先鎖住開頭那一則，回覆、刪除和清理才不會互相交錯。

use std::{
    collections::{BTreeSet, HashMap},
    net::IpAddr,
};

use axum::{
    Json,
    extract::{Request, State},
    http::{Method, StatusCode},
    response::IntoResponse,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Duration, Timelike, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, FromRow, PgConnection, PgPool};
use uuid::Uuid;

use crate::{
    App,
    comment_rules::{self as rules, Blocked},
    django::{self, Signer},
    input::{Input, Text},
    notices,
    site::Site,
    text::is_space,
    users::{Role, User},
    visit::Visit,
    web::{self, Answer, Error, Id},
};

const PAGE_SIZE: i64 = 20;
const COOKIE: &str = "hub_commenter";
const COOKIE_SECONDS: i64 = 365 * 86400;
const TOKEN_SECONDS: f64 = 2.0 * 3600.0;
const LEAST_SECONDS: f64 = 3.0;
/// 短的留言（「好漂亮」）兩個人寫得一樣很正常，長的就不是。
const COPIED_LENGTH: usize = 20;

const CLOSED: &str = "這裡目前不能留言。";
const REFUSED: &str = "無法送出，請重新整理後再試。";
const REPLY_GONE: &str = "要回覆的留言已經不在了，請重新整理。";
const TOO_OFTEN: &str = "留言太頻繁了，請稍後再試。";

// ---- 設定 ----------------------------------------------------------------------------------

#[derive(FromRow, Clone)]
pub struct Settings {
    pub enabled: bool,
    pub review: String,
    pub admin_name: String,
    pub blocked_words: String,
    pub per_10_minutes: i16,
    pub per_day: i16,
    pub pending_limit: i16,
    pub updated_at: Option<DateTime<Utc>>,
}

impl Settings {
    /// 確定有這一筆。
    pub async fn create(db: &mut PgConnection) -> sqlx::Result<()> {
        sqlx::query(
            "INSERT INTO comments_commentsettings (id, enabled, review, admin_name, blocked_words, per_10_minutes, per_day, pending_limit)
             VALUES (1, false, 'first', 'name', '', 3, 20, 200) ON CONFLICT DO NOTHING",
        )
        .execute(db)
        .await?;
        Ok(())
    }

    pub async fn current(db: &mut PgConnection) -> sqlx::Result<Settings> {
        let sql = "SELECT * FROM comments_commentsettings WHERE id = 1";
        if let Some(found) = sqlx::query_as(sql).fetch_optional(&mut *db).await? {
            return Ok(found);
        }
        Settings::create(db).await?;
        sqlx::query_as(sql).fetch_one(db).await
    }

    /// 只有訪客的留言要等審核；有網址的一定要。
    fn needs_review(&self, trusted: bool, has_link: bool) -> bool {
        has_link || self.review == "every" || (self.review == "first" && !trusted)
    }
}

// ---- 一則留言 ------------------------------------------------------------------------------

#[derive(FromRow, Clone)]
pub struct Comment {
    pub id: Uuid,
    pub document_id: Uuid,
    pub parent_id: Option<Uuid>,
    pub reply_to_id: Option<Uuid>,
    pub reply_to_deleted: bool,
    pub text: String,
    pub has_link: bool,
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub deleted_at: Option<DateTime<Utc>>,
    pub user_id: Option<Uuid>,
    pub visitor_id: Option<i64>,
    visitor_name: String,
    role: Option<Role>,
    pub display_name: Option<String>,
    pub username: Option<String>,
    token_hash: Option<String>,
    pub trusted: bool,
    pub blocked: bool,
}

/// 後面接 WHERE。`c` 是 comments_comment。
pub const COMMENT: &str = "SELECT c.id, c.document_id, c.parent_id, c.reply_to_id, c.reply_to_deleted, c.text, c.has_link, c.status,
    c.created_at, c.deleted_at, c.user_id, c.visitor_id, c.visitor_name, u.role, u.display_name, u.username, v.token_hash,
    v.trusted_at IS NOT NULL AS trusted, v.blocked_at IS NOT NULL AS blocked
    FROM comments_comment c LEFT JOIN users_user u ON u.id = c.user_id LEFT JOIN comments_visitor v ON v.id = c.visitor_id ";

/// 公開站顯示的名字和標記。絕不顯示帳號名稱，那是登入用的。
pub fn shown_member(role: Role, display_name: &str, admin_name: &str, site_name: &str) -> (String, &'static str) {
    let name = display_name.trim();
    let or = |other: &str| if name.is_empty() { other.to_string() } else { name.to_string() };
    match role {
        Role::Admin if admin_name == "site" => (site_name.to_string(), "admin"),
        Role::Admin => (or("管理員"), "admin"),
        _ => (or("成員"), "member"),
    }
}

/// 兩位訪客用同一個暱稱時，大多可以從顏色分辨；成員是 0。
pub fn color(token_hash: Option<&str>) -> i64 {
    token_hash.and_then(|hash| i64::from_str_radix(hash.get(..8)?, 16).ok()).map_or(0, |number| 1 + number % 5)
}

/// 連在一起的空白和換行都變成一個空格。
pub fn one_line(text: &str) -> String {
    text.split(is_space).filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ")
}

impl Comment {
    pub fn author(&self, settings: &Settings, site_name: &str) -> (String, &'static str) {
        match self.role {
            Some(role) => shown_member(role, self.display_name.as_deref().unwrap_or(""), &settings.admin_name, site_name),
            None if self.visitor_id.is_some() => (self.visitor_name.clone(), ""),
            None => ("成員".into(), "member"),
        }
    }

    pub fn color(&self) -> i64 {
        color(self.token_hash.as_deref())
    }

    pub fn is_pending(&self) -> bool {
        self.status == "pending"
    }
}

pub async fn by_ids(db: &mut PgConnection, ids: &[Uuid]) -> sqlx::Result<HashMap<Uuid, Comment>> {
    let sql = format!("{COMMENT} WHERE c.id = ANY($1)");
    let found: Vec<Comment> = sqlx::query_as(AssertSqlSafe(sql)).bind(ids).fetch_all(db).await?;
    Ok(found.into_iter().map(|comment| (comment.id, comment)).collect())
}

// ---- 訪客 ----------------------------------------------------------------------------------

#[derive(FromRow, Clone)]
struct Visitor {
    id: i64,
    trusted_at: Option<DateTime<Utc>>,
    blocked_at: Option<DateTime<Utc>>,
}

fn hash_token(token: &str) -> String {
    django::hex(&Sha256::digest(token))
}

async fn find_visitor(db: &mut PgConnection, token: Option<&str>) -> sqlx::Result<Option<Visitor>> {
    let Some(token) = token.filter(|token| !token.is_empty()) else { return Ok(None) };
    sqlx::query_as("SELECT id, trusted_at, blocked_at FROM comments_visitor WHERE token_hash = $1")
        .bind(hash_token(token))
        .fetch_optional(db)
        .await
}

// ---- 誰在看 --------------------------------------------------------------------------------

pub struct Reader {
    user: Option<std::sync::Arc<User>>,
    moderator: bool,
    visitor: Option<Visitor>,
    settings: Settings,
    site_name: String,
}

impl Reader {
    pub async fn of(app: &App, visit: &Visit) -> sqlx::Result<Reader> {
        let mut db = app.pool.acquire().await?;
        let user = visit.user();
        let moderator = match &user {
            Some(user) => user.acts_as_admin(&app.pool).await?,
            None => false,
        };
        // 登入之後只看帳號，不看這個瀏覽器以前寫過什麼。
        let visitor = if user.is_some() { None } else { find_visitor(&mut db, visit.cookie(COOKIE)).await? };
        let settings = Settings::current(&mut db).await?;
        Ok(Reader { user, moderator, visitor, settings, site_name: Site::current(&app.pool).await?.name })
    }

    /// 看得到哪些留言；`$2` 是訪客的 id。
    fn visible(&self, alias: &str) -> String {
        if self.moderator {
            format!("({alias}.deleted_at IS NULL AND ($2::bigint IS NULL OR true))")
        } else {
            format!("({alias}.deleted_at IS NULL AND ({alias}.status = 'approved' OR {alias}.visitor_id = $2))")
        }
    }

    fn visitor_id(&self) -> Option<i64> {
        self.visitor.as_ref().map(|visitor| visitor.id)
    }

    fn wrote(&self, comment: &Comment) -> bool {
        match &self.user {
            Some(user) => comment.user_id == Some(user.id),
            None => comment.visitor_id.is_some() && comment.visitor_id == self.visitor_id(),
        }
    }

    /// 回覆了誰；直接回覆開頭那一則時是 null。
    fn answered(&self, comment: &Comment, targets: &HashMap<Uuid, Comment>) -> Value {
        let gone = json!({ "id": null, "name": null });
        match comment.reply_to_id.and_then(|id| targets.get(&id)) {
            None if comment.reply_to_deleted => gone,
            None => Value::Null,
            Some(target) if target.deleted_at.is_some() => gone,
            Some(target) => json!({ "id": target.id, "name": target.author(&self.settings, &self.site_name).0 }),
        }
    }

    fn row(&self, comment: &Comment, targets: &HashMap<Uuid, Comment>) -> Value {
        if comment.deleted_at.is_some() {
            return json!({ "id": comment.id, "deleted": true });
        }
        let (name, badge) = comment.author(&self.settings, &self.site_name);
        json!({
            "id": comment.id, "deleted": false, "name": name, "badge": badge, "color": comment.color(),
            "created_at": web::time(comment.created_at), "text": comment.text, "reply_to": self.answered(comment, targets),
            "mine": self.wrote(comment), "pending": comment.is_pending(),
        })
    }

    pub async fn show(&self, pool: &PgPool, id: Uuid) -> Result<(Value, Option<Uuid>), Error> {
        let mut db = pool.acquire().await?;
        let comment = by_ids(&mut db, &[id]).await?.remove(&id).ok_or(Error::NoPage)?;
        let targets = by_ids(&mut db, comment.reply_to_id.as_slice()).await?;
        Ok((self.row(&comment, &targets), comment.parent_id))
    }
}

// ---- 讀取 ----------------------------------------------------------------------------------

/// 公開中的文章，回傳有沒有開放留言。
async fn published(db: &mut PgConnection, id: Uuid) -> sqlx::Result<Option<bool>> {
    sqlx::query_scalar(
        "SELECT d.comments_enabled FROM documents_articlepublication p JOIN documents_document d ON d.id = p.document_id
         WHERE p.document_id = $1 AND NOT d.is_trashed",
    )
    .bind(id)
    .fetch_optional(db)
    .await
}

async fn threads(app: &App, reader: &Reader, document: Uuid, page: i64) -> Result<(Vec<Value>, bool), Error> {
    let mut db = app.pool.acquire().await?;
    // 開頭那一則刪掉了，但還看得到回覆時，保留它的位置。
    let sql = format!(
        "{COMMENT} WHERE c.document_id = $1 AND c.parent_id IS NULL AND ({} OR (c.deleted_at IS NOT NULL AND EXISTS (
            SELECT 1 FROM comments_comment r WHERE r.parent_id = c.id AND r.document_id = $1 AND {})))
         ORDER BY c.created_at DESC, c.id DESC LIMIT $3 OFFSET $4",
        reader.visible("c"),
        reader.visible("r")
    );
    let mut roots: Vec<Comment> = sqlx::query_as(AssertSqlSafe(sql))
        .bind(document)
        .bind(reader.visitor_id())
        .bind(PAGE_SIZE + 1)
        .bind((page - 1) * PAGE_SIZE)
        .fetch_all(&mut *db)
        .await?;
    let more = roots.len() as i64 > PAGE_SIZE;
    roots.truncate(PAGE_SIZE as usize);
    let sql =
        format!("{COMMENT} WHERE c.document_id = $1 AND {} AND c.parent_id = ANY($3) ORDER BY c.created_at, c.id", reader.visible("c"));
    let replies: Vec<Comment> = sqlx::query_as(AssertSqlSafe(sql))
        .bind(document)
        .bind(reader.visitor_id())
        .bind(roots.iter().map(|root| root.id).collect::<Vec<_>>())
        .fetch_all(&mut *db)
        .await?;
    let targets = by_ids(&mut db, &replies.iter().filter_map(|reply| reply.reply_to_id).collect::<Vec<_>>()).await?;
    let shown = roots.iter().map(|root| {
        let mut row = reader.row(root, &targets);
        let below = replies.iter().filter(|reply| reply.parent_id == Some(root.id));
        row["replies"] = below.map(|reply| reader.row(reply, &targets)).collect();
        row
    });
    Ok((shown.collect(), more))
}

async fn list(app: &App, visit: &Visit, document: Uuid, takes_comments: bool) -> Answer {
    let query = Input::query(&visit.query());
    let mut fields = query.fields();
    let page = fields.number("page", Some((1, 1000)), true).unwrap_or(1);
    fields.done()?;
    let reader = Reader::of(app, visit).await?;
    if !reader.settings.enabled {
        return web::ok(json!({ "enabled": false }));
    }
    let (rows, more) = threads(app, &reader, document, page).await?;
    let (total, waiting): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE status = 'approved'), count(*) FILTER (WHERE status = 'pending')
         FROM comments_comment WHERE document_id = $1 AND deleted_at IS NULL",
    )
    .bind(document)
    .fetch_one(&app.pool)
    .await?;
    let me = reader.user.as_ref().map(|user| {
        let (name, badge) = shown_member(user.role, &user.display_name, &reader.settings.admin_name, &reader.site_name);
        json!({ "name": name, "badge": badge })
    });
    let trusted = reader.visitor.as_ref().is_some_and(|visitor| visitor.trusted_at.is_some());
    web::ok(json!({
        "enabled": true, "open": takes_comments, "total": total, "waiting": if reader.moderator { waiting } else { 0 },
        "moderator": reader.moderator, "me": me,
        "review": reader.user.is_none() && reader.settings.needs_review(trusted, false),
        "threads": rows, "more": more,
    }))
}

// ---- 新增 ----------------------------------------------------------------------------------

/// 沒有收下留言的原因。
pub enum Stop {
    /// 像是垃圾留言：另外計數。
    Spam(&'static str, Error),
    Other(Error),
}

impl From<Error> for Stop {
    fn from(error: Error) -> Self {
        Stop::Other(error)
    }
}

impl From<sqlx::Error> for Stop {
    fn from(error: sqlx::Error) -> Self {
        Stop::Other(error.into())
    }
}

impl From<Stop> for Error {
    fn from(stop: Stop) -> Self {
        match stop {
            Stop::Spam(_, error) | Stop::Other(error) => error,
        }
    }
}

fn bad(field: &str, text: impl Into<String>) -> Error {
    Error::Invalid(json!({ field: text.into() }))
}

fn too_often() -> Stop {
    Stop::Spam("rate", Error::Status(StatusCode::TOO_MANY_REQUESTS, TOO_OFTEN.into()))
}

/// 鎖住這些留言各自開頭的那一則，順序固定。
pub async fn lock_threads(db: &mut PgConnection, ids: &[Uuid]) -> sqlx::Result<BTreeSet<Uuid>> {
    let locked: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM comments_comment WHERE id IN (SELECT coalesce(parent_id, id) FROM comments_comment WHERE id = ANY($1))
         ORDER BY id FOR UPDATE",
    )
    .bind(ids)
    .fetch_all(db)
    .await?;
    Ok(locked.into_iter().collect())
}

/// 要存的 (parent, reply_to)。
async fn find_thread(db: &mut PgConnection, document: Uuid, target: Uuid) -> Result<(Uuid, Option<Uuid>), Error> {
    let gone = || bad("reply_to", REPLY_GONE);
    let sql = "SELECT parent_id FROM comments_comment WHERE id = $1 AND document_id = $2";
    let found: Option<Option<Uuid>> = sqlx::query_scalar(sql).bind(target).bind(document).fetch_optional(&mut *db).await?;
    let root = found.ok_or_else(gone)?.unwrap_or(target);
    if !lock_threads(db, &[target]).await?.contains(&root) {
        return Err(gone());
    }
    // 鎖住之後再看一次。
    let again: Option<Option<Uuid>> = sqlx::query_scalar(
        "SELECT parent_id FROM comments_comment WHERE id = $1 AND document_id = $2 AND status = 'approved' AND deleted_at IS NULL",
    )
    .bind(target)
    .bind(document)
    .fetch_optional(db)
    .await?;
    Ok((root, again.ok_or_else(gone)?.map(|_| target)))
}

pub enum Author<'a> {
    Member(Uuid),
    Visitor(i64, &'a str),
}

pub async fn add(
    app: &App,
    db: &mut PgConnection,
    document: Uuid,
    text: &str,
    author: Author<'_>,
    reply_to: Option<Uuid>,
    now: DateTime<Utc>,
) -> Result<Uuid, Stop> {
    let takes_comments = published(db, document).await?.ok_or(Error::NoPage)?;
    let settings = Settings::current(db).await?;
    if !(settings.enabled && takes_comments) {
        return Err(bad("detail", CLOSED).into());
    }
    let text = rules::clean_text(text)?;
    let links = rules::count_links(&text);
    // 先鎖這一串再鎖訪客，和核准時的順序相同。
    let (parent, answered) = match reply_to {
        Some(target) => find_thread(db, document, target).await.map(|(root, target)| (Some(root), target))?,
        None => (None, None),
    };
    let (mut pending, mut user, mut visitor, mut shown) = (false, None, None, String::new());
    match author {
        Author::Member(id) => user = Some(id),
        Author::Visitor(id, name) => {
            let found: Visitor = sqlx::query_as("SELECT id, trusted_at, blocked_at FROM comments_visitor WHERE id = $1 FOR UPDATE")
                .bind(id)
                .fetch_one(&mut *db)
                .await?;
            if found.blocked_at.is_some() {
                return Err(Stop::Spam("blocked", bad("detail", REFUSED)));
            }
            shown = rules::clean_name(name)?;
            let site: Option<String> =
                sqlx::query_scalar("SELECT name FROM documents_sitesettings WHERE id = 1").fetch_optional(&mut *db).await?;
            rules::check_visitor_name(db, &site.unwrap_or_else(|| Site::default().name), &shown).await?;
            let words = Blocked::of(&settings.blocked_words);
            if words.is_in(&text) {
                return Err(Stop::Spam("words", bad("text", rules::WORD_REFUSED)));
            }
            if words.is_in(&shown) {
                return Err(Stop::Spam("words", bad("name", rules::NAME_REFUSED)));
            }
            if links > rules::MAX_LINKS {
                return Err(Stop::Spam("links", bad("text", format!("留言最多只能放 {} 個網址。", rules::MAX_LINKS))));
            }
            pending = settings.needs_review(found.trusted_at.is_some(), links > 0);
            visitor = Some(id);
        }
    }
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO comments_comment (id, document_id, parent_id, reply_to_id, reply_to_deleted, user_id, visitor_id, visitor_name, text,
            text_hash, has_link, status, created_at, approved_at)
         VALUES ($1, $2, $3, $4, false, $5, $6, $7, $8, $9, $10, $11, clock_timestamp(), $12)",
    )
    .bind(id)
    .bind(document)
    .bind(parent)
    .bind(answered)
    .bind(user)
    .bind(visitor)
    .bind(&shown)
    .bind(&text)
    .bind(rules::text_hash(&text))
    .bind(links > 0)
    .bind(if pending { "pending" } else { "approved" })
    .bind((!pending).then_some(now))
    .execute(&mut *db)
    .await?;
    notices::comment_added(app, db, id).await?;
    if let Some(visitor) = visitor {
        sqlx::query("UPDATE comments_visitor SET name = $2, last_seen_at = $3 WHERE id = $1")
            .bind(visitor)
            .bind(shown)
            .bind(now)
            .execute(db)
            .await?;
    }
    Ok(id)
}

// ---- 防止機器和洗版 --------------------------------------------------------------------------

/// 用來計數的位址；IPv6 看前 64 位元。只放在記憶體，不和留言存在一起。
pub fn address_key(address: &str) -> String {
    match address.parse::<IpAddr>().map(|address| address.to_canonical()) {
        Ok(IpAddr::V6(address)) => std::net::Ipv6Addr::from_bits(address.to_bits() >> 64 << 64).to_string(),
        Ok(address) => address.to_string(),
        Err(_) => address.to_string(),
    }
}

fn unix_time() -> f64 {
    Utc::now().timestamp_micros() as f64 / 1e6
}

/// 確認簽章、文章和時間，回傳只能用一次的代號。
fn read_token(app: &App, token: &str, document: Uuid) -> Result<String, Stop> {
    let refused = |reason| Stop::Spam(reason, bad("detail", REFUSED));
    let data = Signer::comments(&app.config.secret_key).load(token, None).ok_or_else(|| refused("token"))?;
    let (Some(of), Some(nonce), Some(at)) = (data["d"].as_str(), data["n"].as_str(), data["t"].as_f64()) else {
        return Err(refused("token"));
    };
    let age = unix_time() - at;
    if of != document.to_string() {
        return Err(refused("token"));
    }
    if age > TOKEN_SECONDS {
        // 頁面開著太久：前端會拿新的再送一次。
        return Err(Error::Invalid(json!({ "detail": "停留太久了，請再送出一次。", "code": "token_expired" })).into());
    }
    if age < LEAST_SECONDS {
        return Err(refused("too_fast"));
    }
    Ok(nonce.to_string())
}

struct Given {
    text: String,
    name: String,
    reply_to: Option<Uuid>,
    token: String,
    subject: String,
}

/// 一天內已經送過，而且不是本人收回的。
async fn is_copy(db: &mut PgConnection, document: Uuid, text: &str, visitor: Option<i64>, now: DateTime<Utc>) -> Result<bool, Error> {
    let text = rules::clean_text(text)?;
    let is_short = rules::squeeze(&text).chars().count() < COPIED_LENGTH;
    if is_short && visitor.is_none() {
        return Ok(false);
    }
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM comments_comment WHERE document_id = $1 AND text_hash = $2 AND visitor_id IS NOT NULL
            AND created_at > $3 AND (deleted_at IS NULL OR deleted_by_id IS NOT NULL) AND ($4::bigint IS NULL OR visitor_id = $4))",
    )
    .bind(document)
    .bind(rules::text_hash(&text))
    .bind(now - Duration::days(1))
    .bind(visitor.filter(|_| is_short))
    .fetch_one(db)
    .await?)
}

/// 整個網站一次只處理一位訪客的留言，次數才準確。沒有收下時，次數和代號都不算用掉。
async fn accept(app: &App, visit: &Visit, document: Uuid, given: &Given, nonce: String) -> Result<(Uuid, i64, Option<String>), Stop> {
    let mut db = app.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('comments:visitor-submit'))").execute(&mut *db).await?;
    let (settings, now) = (Settings::current(&mut db).await?, notices::now());
    let memory = &app.limits.comments;
    if memory.used_tokens.is_used(&nonce) {
        return Err(Stop::Spam("token", bad("detail", REFUSED)));
    }
    let key = address_key(&visit.address);
    let (short, long) = memory.sent.counts(&key);
    if long >= settings.per_day.unsigned_abs().into() || short >= settings.per_10_minutes.unsigned_abs().into() {
        return Err(too_often());
    }
    let waiting: i64 = sqlx::query_scalar("SELECT count(*) FROM comments_comment WHERE status = 'pending' AND deleted_at IS NULL")
        .fetch_one(&mut *db)
        .await?;
    if waiting >= settings.pending_limit.into() {
        return Err(Stop::Spam("full", Error::Status(StatusCode::CONFLICT, "目前暫停接受新留言，請晚點再來。".into())));
    }
    let known = find_visitor(&mut db, visit.cookie(COOKIE)).await?;
    if is_copy(&mut db, document, &given.text, known.as_ref().map(|visitor| visitor.id), now).await? {
        return Err(Stop::Spam("duplicate", bad("text", "這則留言已經送出過了。")));
    }
    let (visitor, token) = match known {
        Some(visitor) => (visitor.id, visit.cookie(COOKIE).map(str::to_string)),
        None => {
            let token = URL_SAFE_NO_PAD.encode(django::random_bytes::<32>());
            let sql = "INSERT INTO comments_visitor (token_hash, name, created_at, last_seen_at) VALUES ($1, '', now(), $2) RETURNING id";
            (sqlx::query_scalar(sql).bind(hash_token(&token)).bind(now).fetch_one(&mut *db).await?, Some(token))
        }
    };
    let author = Author::Visitor(visitor, &given.name);
    let id = add(app, &mut db, document, &given.text, author, given.reply_to, now).await?;
    // 還鎖著的時候記下來，下一位才看得到。
    memory.used_tokens.first(nonce);
    memory.sent.record(&key);
    db.commit().await?;
    Ok((id, visitor, token))
}

async fn submit(app: &App, visit: &Visit, document: Uuid, given: &Given) -> Result<(Uuid, i64, Option<String>), Error> {
    let tried = async {
        if app.limits.comments.tries.check(&address_key(&visit.address)).is_err() {
            return Err(too_often());
        }
        if !given.subject.is_empty() {
            return Err(Stop::Spam("hidden_field", bad("detail", REFUSED)));
        }
        let nonce = read_token(app, &given.token, document)?;
        accept(app, visit, document, given, nonce).await
    }
    .await;
    if let Err(Stop::Spam(reason, _)) = &tried {
        let hour = Utc::now().with_minute(0).and_then(|at| at.with_second(0)).and_then(|at| at.with_nanosecond(0));
        sqlx::query(
            "INSERT INTO comments_blockedcount AS b (hour, reason, count) VALUES ($1, $2, 1)
             ON CONFLICT (hour, reason) DO UPDATE SET count = b.count + 1",
        )
        .bind(hour)
        .bind(reason)
        .execute(&app.pool)
        .await?;
    }
    tried.map_err(Error::from)
}

/// 成員每分鐘最多 10 則。
pub fn check_member_rate(app: &App, user: Uuid) -> Result<crate::limits::Taken, Error> {
    app.limits.comments.members.take(&user.to_string()).map_err(|_| too_often().into())
}

pub async fn comments(State(app): State<App>, visit: Visit, Id(document): Id, request: Request) -> Answer {
    let mut db = app.pool.acquire().await?;
    let takes_comments = published(&mut db, document).await?.ok_or(Error::Missing("ArticlePublication"))?;
    let settings = Settings::current(&mut db).await?;
    drop(db);
    if visit.method != Method::POST {
        return list(&app, &visit, document, settings.enabled && takes_comments).await;
    }
    if !settings.enabled {
        return Err(Error::NoPage);
    }
    let input = Input::read_json(&app, request).await?;
    let mut fields = input.fields();
    let mut text = |name: &str, most, required| fields.text(name, Text { most, required, blank: true, trim: false }).unwrap_or_default();
    let (body, name) = (text("text", 5000, true), text("name", 200, false));
    let reply_to = fields.id_or_null("reply_to", false).flatten();
    let mut text = |name: &str, most| fields.text(name, Text { most, required: false, blank: true, trim: false }).unwrap_or_default();
    let given = Given { text: body, name, reply_to, token: text("token", 500), subject: text("subject", 5000) };
    fields.done()?;

    let (id, visitor, token) = match visit.user() {
        Some(user) => {
            check_member_rate(&app, user.id)?;
            let mut db = app.pool.begin().await?;
            let id = add(&app, &mut db, document, &given.text, Author::Member(user.id), given.reply_to, notices::now()).await?;
            db.commit().await?;
            (id, None, None)
        }
        None => submit(&app, &visit, document, &given).await.map(|(id, visitor, token)| (id, Some(visitor), token))?,
    };
    // 再讀一次，這次已經認得這位訪客。
    let mut reader = Reader::of(&app, &visit).await?;
    reader.visitor = visitor.map(|id| Visitor { id, trusted_at: None, blocked_at: None });
    if let Some(token) = token {
        visit.set_cookie_at("/api/public/", COOKIE, &token, Some(COOKIE_SECONDS), true);
    }
    created(&app, &reader, id, None).await
}

/// 剛新增的留言。
pub async fn created(app: &App, reader: &Reader, id: Uuid, approved: Option<bool>) -> Answer {
    let (comment, parent) = reader.show(&app.pool, id).await?;
    let mut body = json!({ "comment": comment, "parent": parent });
    if let Some(approved) = approved {
        body["approved"] = json!(approved);
    }
    Ok((StatusCode::CREATED, Json(body)).into_response())
}

/// 開始寫的時候來拿，送出時附上。
pub async fn token(State(app): State<App>, Id(document): Id) -> Answer {
    let mut db = app.pool.acquire().await?;
    let takes_comments = published(&mut db, document).await?.ok_or(Error::Missing("ArticlePublication"))?;
    if !(takes_comments && Settings::current(&mut db).await?.enabled) {
        return Err(Error::NoPage);
    }
    let nonce = URL_SAFE_NO_PAD.encode(django::random_bytes::<12>());
    let data = json!({ "d": document, "n": nonce, "t": unix_time() });
    let token = Signer::comments(&app.config.secret_key).dump(&data, false);
    web::ok(json!({ "token": token, "least_seconds": LEAST_SECONDS as i64 }))
}

/// 收回自己的留言；留言功能關掉之後也可以。
pub async fn own_comment(State(app): State<App>, visit: Visit, Id(id): Id) -> Answer {
    let mut db = app.pool.begin().await?;
    let deleted = match visit.user() {
        Some(user) => delete(&mut db, &[id], Some(user.id), Whose::Member(user.id), notices::now()).await?,
        None => match find_visitor(&mut db, visit.cookie(COOKIE)).await? {
            Some(visitor) => delete(&mut db, &[id], None, Whose::Visitor(visitor.id), notices::now()).await?,
            None => Vec::new(),
        },
    };
    if deleted.is_empty() {
        return Err(Error::NoPage);
    }
    db.commit().await?;
    Ok(web::empty(StatusCode::NO_CONTENT))
}

// ---- 刪除 ----------------------------------------------------------------------------------

/// 一則有變動的留言。
#[derive(FromRow, Clone)]
pub struct Touched {
    pub id: Uuid,
    pub document_id: Uuid,
    pub visitor_id: Option<i64>,
}

#[derive(Clone, Copy)]
pub enum Whose {
    Anyone,
    Member(Uuid),
    Visitor(i64),
}

/// 馬上看不到；內容在一天之後才由 `purge` 清掉。
pub async fn delete(
    db: &mut PgConnection,
    ids: &[Uuid],
    actor: Option<Uuid>,
    whose: Whose,
    now: DateTime<Utc>,
) -> sqlx::Result<Vec<Touched>> {
    lock_threads(db, ids).await?;
    let (user, visitor) = match whose {
        Whose::Anyone => (None, None),
        Whose::Member(id) => (Some(id), None),
        Whose::Visitor(id) => (None, Some(id)),
    };
    sqlx::query_as(
        "UPDATE comments_comment SET deleted_at = $2, deleted_by_id = $3 WHERE id = ANY($1) AND deleted_at IS NULL
            AND ($4::uuid IS NULL OR user_id = $4) AND ($5::bigint IS NULL OR visitor_id = $5) RETURNING id, document_id, visitor_id",
    )
    .bind(ids)
    .bind(now)
    .bind(actor)
    .bind(user)
    .bind(visitor)
    .fetch_all(db)
    .await
}

/// 清掉刪除滿一天的留言，忘記 90 天沒來而且沒有留下任何東西的訪客。回傳清掉幾則。
pub async fn purge(pool: &PgPool) -> sqlx::Result<u64> {
    let before = Utc::now() - Duration::hours(24);
    let roots: Vec<Uuid> =
        sqlx::query_scalar("SELECT DISTINCT coalesce(parent_id, id) FROM comments_comment WHERE deleted_at < $1 ORDER BY 1")
            .bind(before)
            .fetch_all(pool)
            .await?;
    let mut cleared = 0;
    for root in roots {
        let mut db = pool.begin().await?;
        cleared += purge_thread(&mut db, root, before).await?;
        db.commit().await?;
    }
    sqlx::query(
        "DELETE FROM comments_visitor v WHERE trusted_at IS NULL AND blocked_at IS NULL AND last_seen_at < now() - interval '90 days'
            AND NOT EXISTS (SELECT 1 FROM comments_comment c WHERE c.visitor_id = v.id)",
    )
    .execute(pool)
    .await?;
    sqlx::query("DELETE FROM comments_blockedcount WHERE hour < now() - interval '30 days'").execute(pool).await?;
    Ok(cleared)
}

/// 開頭那一則還有回覆時，只清空內容，保留位置。
async fn purge_thread(db: &mut PgConnection, root: Uuid, before: DateTime<Utc>) -> sqlx::Result<u64> {
    let found: Option<(Option<DateTime<Utc>>, String)> =
        sqlx::query_as("SELECT deleted_at, text FROM comments_comment WHERE id = $1 FOR UPDATE")
            .bind(root)
            .fetch_optional(&mut *db)
            .await?;
    let Some((deleted_at, text)) = found else { return Ok(0) };
    sqlx::query(
        "UPDATE comments_comment SET reply_to_deleted = true, reply_to_id = NULL
         WHERE reply_to_id IN (SELECT id FROM comments_comment WHERE parent_id = $1 AND deleted_at < $2)",
    )
    .bind(root)
    .bind(before)
    .execute(&mut *db)
    .await?;
    let sql = "DELETE FROM comments_comment WHERE parent_id = $1 AND deleted_at < $2";
    let mut cleared = sqlx::query(sql).bind(root).bind(before).execute(&mut *db).await?.rows_affected();
    if deleted_at.is_none_or(|at| at >= before) {
        return Ok(cleared);
    }
    let sql = "DELETE FROM comments_comment c WHERE id = $1 AND NOT EXISTS (SELECT 1 FROM comments_comment r WHERE r.parent_id = c.id)";
    if sqlx::query(sql).bind(root).execute(&mut *db).await?.rows_affected() > 0 {
        cleared += 1;
    } else if !text.is_empty() {
        sqlx::query(
            "UPDATE comments_comment SET text = '', text_hash = '', visitor_name = '', has_link = false, user_id = NULL, visitor_id = NULL,
                approved_by_id = NULL, deleted_by_id = NULL WHERE id = $1",
        )
        .bind(root)
        .execute(db)
        .await?;
        cleared += 1;
    }
    Ok(cleared)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_counted_per_household() {
        assert_eq!(address_key("::ffff:192.0.2.1"), "192.0.2.1");
        assert_eq!(address_key("2001:db8:1:2:3:4:5:6"), address_key("2001:db8:1:2::9"));
        assert_ne!(address_key("2001:db8:1:2::1"), address_key("2001:db8:1:3::1"));
        assert_eq!(address_key("x"), "x");
    }

    #[test]
    fn members_never_show_their_username() {
        assert_eq!(shown_member(Role::Admin, " ", "name", "站"), ("管理員".into(), "admin"));
        assert_eq!(shown_member(Role::Admin, "王", "site", "站"), ("站".into(), "admin"));
        assert_eq!(shown_member(Role::Viewer, "", "site", "站"), ("成員".into(), "member"));
        assert_eq!((color(None), color(Some("00000006ab"))), (0, 2));
    }
}
