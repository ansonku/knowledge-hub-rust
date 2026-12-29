//! Telegram。對應 messaging/。網頁只把要送的訊息寫進資料庫，由 messenger 服務和 Telegram 聯絡。

use std::sync::LazyLock;

use axum::{
    extract::{Path, Request, State},
    http::{Method, StatusCode},
};
use chrono::{DateTime, Duration, Utc};
use qrcode::{Color, EcLevel, QrCode};
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, PgConnection, PgPool, types::Json};
use uuid::Uuid;

use crate::{
    App, connections, django,
    input::{Input, Text},
    notices::{self, CATEGORIES, EVENTS, Message, Switches},
    system::is_online,
    telegram::Client,
    users::{User, audit},
    visit::Visit,
    web::{self, Answer, Error},
};

/// 目前的 Bot token。
pub struct Token {
    pub value: Option<String>,
    /// env、site 或空的（沒有設定）。
    pub source: &'static str,
    /// ok、missing 或 undecryptable。
    pub state: &'static str,
    pub tail: String,
    pub bot: String,
}

impl Token {
    /// 環境變數的優先。從別台主機的備份還原時密鑰不同，解不開就停用，不會和原本的主機搶訊息。
    pub async fn current(app: &App) -> sqlx::Result<Token> {
        let row: Option<(String, String, String)> =
            sqlx::query_as("SELECT token_encrypted, token_tail, bot_username FROM messaging_telegramconfig WHERE id = 1")
                .fetch_optional(&app.pool)
                .await?;
        let (sealed, tail, bot) = row.unwrap_or_default();
        if let Some(value) = &app.config.telegram_token {
            let tail = value.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
            return Ok(Token { value: Some(value.clone()), source: "env", state: "ok", tail, bot });
        }
        if sealed.is_empty() {
            return Ok(Token { value: None, source: "", state: "missing", tail: String::new(), bot: String::new() });
        }
        let value = app.config.mfa.decrypt(&sealed);
        let state = if value.is_some() { "ok" } else { "undecryptable" };
        Ok(Token { value, source: "site", state, tail, bot })
    }
}

/// messenger 服務最後回報的狀態。
#[derive(sqlx::FromRow, Default)]
pub struct Messenger {
    pub seen_at: Option<DateTime<Utc>>,
    pub bot_status: String,
    pub last_error: String,
    /// 沒有綁定的帳號傳來的訊息，每小時幾則。
    ignored: Json<Map<String, Value>>,
}

impl Messenger {
    pub async fn current(pool: &PgPool) -> sqlx::Result<Messenger> {
        let sql = "SELECT seen_at, bot_status, last_error, ignored FROM messaging_messengerstate WHERE id = 1";
        Ok(sqlx::query_as(sql).fetch_optional(pool).await?.unwrap_or_default())
    }

    fn ignored_last_day(&self) -> i64 {
        let since = (Utc::now() - Duration::hours(24)).format("%Y-%m-%dT%H").to_string();
        self.ignored.iter().filter(|(hour, _)| **hour > since).filter_map(|(_, count)| count.as_i64()).sum()
    }

    /// 服務停了的時候，上次的連線結果不能代表現在。
    pub fn bot_state(&self, token: &Token) -> &'static str {
        match (token.state, self.bot_status.as_str()) {
            ("ok", "invalid") => "invalid",
            ("ok", _) if !is_online(self.seen_at) => "offline",
            ("ok", "error") => "error",
            (state, _) => state,
        }
    }
}

pub async fn health(app: &App) -> sqlx::Result<Value> {
    let (token, state) = (Token::current(app).await?, Messenger::current(&app.pool).await?);
    let bot = Some(state.bot_state(&token)).filter(|bot| ["undecryptable", "invalid"].contains(bot));
    Ok(json!({ "messenger_stopped": state.seen_at.is_some() && !is_online(state.seen_at), "bot_problem": bot }))
}

// ---- 管理中心的「通知」頁 ---------------------------------------------------------------------

const BAD_TOKEN: &str = "這不像是 Bot token。格式是「數字:英數字串」，在 @BotFather 建立 bot 時取得。";
const FROM_ENV: &str = "Bot token 由 .env 的 TELEGRAM_BOT_TOKEN 設定，請在主機上修改。";
/// 每人每天最多傳幾張相片，和 Telegram 的檔案上限。
pub const DAILY: i32 = 200;
pub const MAX_MB: i64 = 20;
pub const NEW_COLLECTION: &str = "Telegram 上傳";
/// 相片可以放進去的文件。
pub const ALBUM: &str = " d.format = 'md' AND d.presentation = 'gallery' AND NOT d.is_trashed ";
const SERVICE: [(&str, &str); 6] = [
    ("test", "測試通知"),
    ("linked", "綁定"),
    ("unlinked", "解除綁定"),
    ("relinked", "改綁"),
    ("reply", "回覆"),
    ("stranger", "未綁定的帳號"),
];

fn refuse<T>(text: impl Into<String>) -> Result<T, Error> {
    Err(Error::Invalid(json!({ "detail": text.into() })))
}

#[derive(sqlx::FromRow)]
struct Linked {
    user_id: Uuid,
    telegram_user_id: i64,
    display_name: String,
    username: String,
    linked_at: DateTime<Utc>,
}

impl Linked {
    fn payload(&self) -> Value {
        json!({ "display_name": self.display_name, "username": self.username, "linked_at": web::time(self.linked_at) })
    }
}

const LINKED: &str = "SELECT user_id, telegram_user_id, display_name, username, linked_at FROM messaging_telegramlink";

/// 所有集合和完整的路徑，順序和側邊欄相同。
async fn collection_paths(pool: &PgPool) -> sqlx::Result<Vec<Value>> {
    fn walk(rows: &[(Uuid, Option<Uuid>, String)], parent: Option<Uuid>, before: &str, found: &mut Vec<Value>) {
        for (id, _, name) in rows.iter().filter(|row| row.1 == parent) {
            let name = format!("{before}{name}");
            found.push(json!({ "id": id, "name": name }));
            walk(rows, Some(*id), &format!("{name} › "), found);
        }
    }
    let rows: Vec<(Uuid, Option<Uuid>, String)> =
        sqlx::query_as("SELECT id, parent_id, name FROM documents_category ORDER BY position, name, id").fetch_all(pool).await?;
    let mut found = Vec::new();
    walk(&rows, None, "", &mut found);
    Ok(found)
}

async fn uploads(pool: &PgPool) -> sqlx::Result<Value> {
    let sql = format!(
        "SELECT c.uploads_enabled, (SELECT d.id FROM documents_document d WHERE d.id = c.default_album_id AND {ALBUM}), c.new_album_category_id
         FROM messaging_telegramconfig c WHERE c.id = 1"
    );
    let row: Option<(bool, Option<Uuid>, Option<Uuid>)> = sqlx::query_as(AssertSqlSafe(sql)).fetch_optional(pool).await?;
    let (enabled, album, category) = row.unwrap_or((true, None, None));
    let sql = format!("SELECT d.id, d.title FROM documents_document d WHERE {ALBUM} ORDER BY d.updated_at DESC LIMIT 200");
    let albums: Vec<(Uuid, String)> = sqlx::query_as(AssertSqlSafe(sql)).fetch_all(pool).await?;
    let albums: Vec<Value> = albums.into_iter().map(|(id, title)| json!({ "id": id, "title": title })).collect();
    let notebooks: Option<bool> =
        sqlx::query_scalar("SELECT enabled FROM mistakes_mistakesettings WHERE id = 1").fetch_optional(pool).await?;
    Ok(json!({
        "enabled": enabled, "default_album": album, "new_album_category": category, "albums": albums,
        "categories": collection_paths(pool).await?, "notebooks": notebooks.unwrap_or(false),
        "daily": DAILY, "max_mb": MAX_MB, "collection": NEW_COLLECTION,
    }))
}

#[derive(sqlx::FromRow)]
struct Sent {
    id: i64,
    created_at: DateTime<Utc>,
    summary: String,
    event: String,
    status: String,
    attempts: i16,
    error: String,
    name: Option<String>,
}

async fn overview(app: &App, user: &User) -> Result<Value, Error> {
    let pool = &app.pool;
    let (token, state) = (Token::current(app).await?, Messenger::current(pool).await?);
    let current = state.bot_state(&token);
    let error = if ["invalid", "error"].contains(&current) { state.last_error.as_str() } else { "" };
    let pending: i64 = sqlx::query_scalar("SELECT count(*) FROM messaging_outbox WHERE status = 'pending'").fetch_one(pool).await?;
    let links: Vec<Linked> = sqlx::query_as(LINKED).fetch_all(pool).await?;
    let admins: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, coalesce(nullif(display_name, ''), username) FROM users_user WHERE role = 'admin' AND is_active ORDER BY date_joined",
    )
    .fetch_all(pool)
    .await?;
    let admins: Vec<Value> = admins
        .into_iter()
        .map(|(id, name)| {
            let link = links.iter().find(|link| link.user_id == id).map(Linked::payload);
            json!({ "id": id, "name": name, "me": id == user.id, "link": link })
        })
        .collect();
    let switches = Switches::current(&mut *pool.acquire().await?).await?;
    let events: Vec<Value> = EVENTS
        .iter()
        .map(|event| {
            json!({
                "key": event.key, "category": event.category, "label": event.label, "hint": event.hint, "default": event.default,
                "enabled": switches.is_on(event.key),
            })
        })
        .collect();
    let recent: Vec<Sent> = sqlx::query_as(
        "SELECT o.id, o.created_at, o.summary, o.event, o.status, o.attempts, o.error, coalesce(nullif(u.display_name, ''), u.username) AS name
         FROM messaging_outbox o LEFT JOIN users_user u ON u.id = o.user_id ORDER BY o.created_at DESC, o.id DESC LIMIT 20",
    )
    .fetch_all(pool)
    .await?;
    let recent: Vec<Value> = recent
        .into_iter()
        .map(|row| {
            let service = SERVICE.iter().find(|(key, _)| *key == row.event).map(|(_, label)| *label);
            let label = notices::event_of(&row.event).map(|event| event.label).or(service).unwrap_or(&row.event);
            json!({
                "id": row.id, "created_at": web::time(row.created_at), "summary": row.summary, "event": row.event, "label": label,
                "status": row.status, "attempts": row.attempts, "error": row.error, "to": row.name.as_deref().unwrap_or(""),
            })
        })
        .collect();
    let categories: Vec<Value> = CATEGORIES.iter().map(|(key, label)| json!({ "key": key, "label": label })).collect();
    Ok(json!({
        "bot": { "state": current, "source": token.source, "tail": token.tail, "username": token.bot, "error": error },
        "messenger": {
            "online": is_online(state.seen_at), "seen_at": state.seen_at.map(web::time), "pending": pending, "ignored": state.ignored_last_day(),
        },
        "admins": admins, "categories": categories, "events": events, "include_own": switches.include_own, "recent": recent,
        "mfa": user.totp(pool).await?.is_some(), "uploads": uploads(pool).await?,
    }))
}

pub async fn show(State(app): State<App>, visit: Visit) -> Answer {
    web::ok(overview(&app, &*visit.member()?).await?)
}

async fn confirm(visit: &Visit, user: &User, input: &Input) -> Result<(), Error> {
    connections::confirm(visit, user, &input.shown("code"), &input.shown("password")).await
}

/// 設定或清除 Bot token。只存加密後的，之後也不會再顯示。
pub async fn token(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    static SHAPE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]{5,16}:[A-Za-z0-9_-]{30,64}$").expect("固定的規則"));
    let user = visit.member()?;
    if app.config.telegram_token.is_some() {
        return refuse(FROM_ENV);
    }
    let input = Input::read(&app, request).await?;
    if visit.method == Method::DELETE {
        confirm(&visit, &user, &input).await?;
        clear_token(&app, &user).await?;
        return web::ok(overview(&app, &user).await?);
    }
    let mut fields = input.fields();
    let value = fields.text("token", Text { most: 200, ..Text::required() });
    fields.done()?;
    let value = value.unwrap_or_default();
    if !SHAPE.is_match(&value) {
        return refuse(BAD_TOKEN);
    }
    confirm(&visit, &user, &input).await?;
    let bot = match Client::new(&app, &value).name().await {
        Ok(Some(bot)) => bot,
        Ok(None) => return refuse("Telegram 沒有回傳 bot 的名稱，請稍後再試。"),
        Err(failure) if failure.status == 401 => {
            return refuse("Telegram 不接受這個 token，請確認是否複製完整，或在 @BotFather 用 /token 重新取得。");
        }
        Err(failure) => {
            let why = if failure.description.is_empty() { "請稍後再試" } else { &failure.description };
            return refuse(format!("現在無法連到 Telegram 確認 token：{why}"));
        }
    };
    let removed = save_token(&app, &user, &value, &bot).await?;
    let mut body = overview(&app, &user).await?;
    body["unlinked"] = json!(removed);
    web::ok(body)
}

async fn lock_config(db: &mut PgConnection) -> sqlx::Result<(String, String, String)> {
    sqlx::query(
        "INSERT INTO messaging_telegramconfig (id, token_encrypted, token_tail, bot_username, uploads_enabled) VALUES (1, '', '', '', true)
         ON CONFLICT DO NOTHING",
    )
    .execute(&mut *db)
    .await?;
    sqlx::query_as("SELECT token_encrypted, token_tail, bot_username FROM messaging_telegramconfig WHERE id = 1 FOR UPDATE")
        .fetch_one(db)
        .await
}

/// 同一個 bot 換 token 時綁定都還有效；換成別的 bot 就要重新綁定。回傳解除了幾個綁定。
async fn save_token(app: &App, user: &User, value: &str, bot: &str) -> Result<usize, Error> {
    let mut db = app.pool.begin().await?;
    let (_, _, before) = lock_config(&mut db).await?;
    let tail = &value[value.len() - 4..];
    sqlx::query(
        "UPDATE messaging_telegramconfig SET token_encrypted = $1, token_tail = $2, bot_username = $3, updated_at = now(), updated_by_id = $4
         WHERE id = 1",
    )
    .bind(app.config.mfa.encrypt(value))
    .bind(tail)
    .bind(bot)
    .bind(user.id)
    .execute(&mut *db)
    .await?;
    let mut removed = 0;
    if !before.is_empty() && before.to_lowercase() != bot.to_lowercase() {
        let stale: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT user_id, coalesce(nullif(username, ''), display_name) FROM messaging_telegramlink WHERE upper(bot_username) <> upper($1)",
        )
        .bind(bot)
        .fetch_all(&mut *db)
        .await?;
        for (owner, name) in &stale {
            audit(&mut db, "telegram_unlinked", *owner, Some(user.id), json!({ "reason": "bot_changed", "telegram": name })).await?;
            remove_link(&mut db, *owner).await?;
        }
        removed = stale.len();
    }
    let details = json!({ "bot": bot, "tail": tail, "unlinked": removed });
    audit(&mut db, "telegram_token_updated", user.id, Some(user.id), details).await?;
    db.commit().await?;
    Ok(removed)
}

async fn clear_token(app: &App, user: &User) -> Result<(), Error> {
    let mut db = app.pool.begin().await?;
    let (sealed, tail, _) = lock_config(&mut db).await?;
    if !sealed.is_empty() {
        // 留著 bot 的名稱：之後放回同一個 bot 的 token 時，綁定還有效。
        sqlx::query("UPDATE messaging_telegramconfig SET token_encrypted = '', token_tail = '', updated_at = now(), updated_by_id = $1 WHERE id = 1")
            .bind(user.id)
            .execute(&mut *db)
            .await?;
        audit(&mut db, "telegram_token_removed", user.id, Some(user.id), json!({ "tail": tail })).await?;
    }
    db.commit().await?;
    Ok(())
}

/// 還沒加入的相片也一起刪掉。
pub async fn remove_link(db: &mut PgConnection, user: Uuid) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM messaging_pendingphoto WHERE link_id IN (SELECT id FROM messaging_telegramlink WHERE user_id = $1)")
        .bind(user)
        .execute(&mut *db)
        .await?;
    sqlx::query("DELETE FROM messaging_telegramlink WHERE user_id = $1").bind(user).execute(db).await?;
    Ok(())
}

pub async fn unlink(db: &mut PgConnection, user: Uuid, actor: Option<Uuid>, reason: &str) -> sqlx::Result<bool> {
    let sql = "SELECT chat_id, coalesce(nullif(username, ''), display_name) FROM messaging_telegramlink WHERE user_id = $1 FOR UPDATE";
    let found: Option<(i64, String)> = sqlx::query_as(sql).bind(user).fetch_optional(&mut *db).await?;
    let Some((chat, name)) = found else { return Ok(false) };
    audit(db, "telegram_unlinked", user, actor, json!({ "reason": reason, "telegram": name })).await?;
    let message = Message::new("已解除綁定", "這個 Telegram 帳號不會再收到 Knowledge Hub 的訊息。", "");
    notices::queue(db, user, chat, "unlinked", &message).await?;
    remove_link(db, user).await?;
    Ok(true)
}

/// 只存雜湊值；打開 Telegram 按「開始」時由 messenger 核對。
pub fn code_hash(code: &str) -> String {
    django::hex(&Sha256::digest(code.as_bytes()))
}

fn qr_code(url: &str) -> Result<String, Error> {
    let code = QrCode::with_error_correction_level(url, EcLevel::M).map_err(|_| Error::Broken("無法產生 QR Code"))?;
    let size = (code.width() + 4) * 4;
    let mut path = String::new();
    for (at, color) in code.to_colors().into_iter().enumerate() {
        if color == Color::Dark {
            path += &format!("M{} {}.5h1", at % code.width() + 2, at / code.width() + 2);
        }
    }
    let svg = format!(
        "<svg xmlns='http://www.w3.org/2000/svg' width='{size}' height='{size}' class='segno'><path transform='scale(4)' class='qrline' stroke='#101828' d='{path}'/></svg>"
    );
    Ok(format!("data:image/svg+xml;charset=utf-8,{}", percent_encoding::utf8_percent_encode(&svg, percent_encoding::NON_ALPHANUMERIC)))
}

/// 產生綁定用的一次性網址，或解除自己的綁定。
pub async fn link(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    if visit.method == Method::DELETE {
        let mut db = app.pool.begin().await?;
        unlink(&mut db, user.id, Some(user.id), "self").await?;
        db.commit().await?;
        return web::ok(overview(&app, &user).await?);
    }
    let token = Token::current(&app).await?;
    if token.state != "ok" || token.bot.is_empty() {
        return refuse("請先設定 Bot token。");
    }
    confirm(&visit, &user, &input).await?;
    let code = base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, django::random_bytes::<24>());
    let mut db = app.pool.begin().await?;
    sqlx::query("DELETE FROM messaging_linkcode WHERE user_id = $1 AND used_at IS NULL").bind(user.id).execute(&mut *db).await?;
    let (id, expires): (i64, DateTime<Utc>) = sqlx::query_as(
        "INSERT INTO messaging_linkcode (user_id, code_hash, created_at, expires_at) VALUES ($1, $2, now(), now() + interval '10 minutes')
         RETURNING id, expires_at",
    )
    .bind(user.id)
    .bind(code_hash(&code))
    .fetch_one(&mut *db)
    .await?;
    db.commit().await?;
    let url = format!("https://t.me/{}?start={code}", token.bot);
    let qr = qr_code(&url)?;
    Ok(web::reply(StatusCode::CREATED, json!({ "id": id, "url": url, "expires_at": web::time(expires), "qr": qr })))
}

/// 綁定的網址用了沒有。
pub async fn link_status(State(app): State<App>, visit: Visit, Path(number): Path<String>) -> Answer {
    let user = visit.member()?;
    type Code = (DateTime<Utc>, Option<DateTime<Utc>>, Option<i64>);
    let found: Option<Code> =
        sqlx::query_as("SELECT expires_at, used_at, used_by_telegram_id FROM messaging_linkcode WHERE id = $1 AND user_id = $2")
            .bind(number.parse::<i64>().unwrap_or(-1))
            .bind(user.id)
            .fetch_optional(&app.pool)
            .await?;
    let Some((expires, used, by)) = found else { return Err(Error::Missing("LinkCode")) };
    let sql = format!("{LINKED} WHERE user_id = $1");
    let link: Option<Linked> = sqlx::query_as(AssertSqlSafe(sql)).bind(user.id).fetch_optional(&app.pool).await?;
    if used.is_some()
        && let Some(link) = link.filter(|link| Some(link.telegram_user_id) == by)
    {
        return web::ok(json!({ "status": "linked", "link": link.payload() }));
    }
    if used.is_some() || expires <= Utc::now() {
        return web::ok(json!({ "status": "expired" }));
    }
    web::ok(json!({ "status": "waiting", "expires_at": web::time(expires) }))
}

/// 要通知哪些事。
pub async fn events(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let wanted = fields.flags("events");
    let include_own = fields.flag("include_own", true);
    fields.done()?;
    let wanted = wanted.unwrap_or_default();
    let mut unknown: Vec<&str> = wanted.iter().map(|one| one.0.as_str()).filter(|key| notices::event_of(key).is_none()).collect();
    if !unknown.is_empty() {
        unknown.sort_unstable();
        return refuse(format!("不認得的事件：{}", unknown.join(", ")));
    }
    let mut db = app.pool.begin().await?;
    notices::switch(&mut db, user.id, &wanted, include_own).await?;
    db.commit().await?;
    web::ok(overview(&app, &user).await?)
}

pub async fn send_test(State(app): State<App>, visit: Visit) -> Answer {
    let user = visit.member()?;
    let mut db = app.pool.acquire().await?;
    let chat: Option<i64> =
        sqlx::query_scalar("SELECT chat_id FROM messaging_telegramlink WHERE user_id = $1").bind(user.id).fetch_optional(&mut *db).await?;
    let Some(chat) = chat else { return refuse("請先綁定你的 Telegram。") };
    let message = Message::new("測試通知", "從管理中心送出。看到這則表示通知設定正常。", "");
    notices::queue(&mut db, user.id, chat, "test", &message).await?;
    drop(db);
    Ok(web::reply(StatusCode::CREATED, overview(&app, &user).await?))
}

/// 用 Telegram 傳相片：開關、預設的相簿，以及新相簿放在哪個集合。
pub async fn update_uploads(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let enabled = fields.flag("enabled", true);
    let album = fields.id_or_null("default_album", true);
    let category = fields.id_or_null("new_album_category", true);
    fields.done()?;
    let (album, category) = (album.flatten(), category.flatten());
    let mut db = app.pool.begin().await?;
    let sql = format!("SELECT d.title FROM documents_document d WHERE d.id = $1 AND {ALBUM}");
    let title: Option<String> = sqlx::query_scalar(AssertSqlSafe(sql)).bind(album).fetch_optional(&mut *db).await?;
    if album.is_some() && title.is_none() {
        return refuse("預設相簿只能選呈現方式是「相簿」的 Markdown 文件。");
    }
    let name: Option<String> =
        sqlx::query_scalar("SELECT name FROM documents_category WHERE id = $1").bind(category).fetch_optional(&mut *db).await?;
    if category.is_some() && name.is_none() {
        return refuse("找不到這個集合。");
    }
    lock_config(&mut db).await?;
    sqlx::query("UPDATE messaging_telegramconfig SET uploads_enabled = $1, default_album_id = $2, new_album_category_id = $3 WHERE id = 1")
        .bind(enabled)
        .bind(album)
        .bind(category)
        .execute(&mut *db)
        .await?;
    let details = json!({ "enabled": enabled, "default_album": title.unwrap_or_default(), "collection": name.unwrap_or_default() });
    audit(&mut db, "telegram_uploads_updated", user.id, Some(user.id), details).await?;
    db.commit().await?;
    web::ok(overview(&app, &user).await?)
}
