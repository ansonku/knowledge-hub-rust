//! 通知管理員的 Telegram 訊息。這裡只排進佇列（messaging_outbox），由 messenger 服務送出。對應 messaging/notify.py 與 comments.py。

use std::sync::OnceLock;

use chrono::{DateTime, Duration, SubsecRound, Utc};
use serde_json::{Map, Value, json};
use sqlx::{Connection, FromRow, PgConnection, types::Json};
use uuid::Uuid;

use crate::users::{self, Role, User};

/// 網站對外的網址，啟動時設定；訊息裡的連結都從這裡開始。
pub static ORIGIN: OnceLock<String> = OnceLock::new();

/// 一種通知。順序和 Django 版相同。
pub struct Event {
    pub key: &'static str,
    pub category: &'static str,
    pub label: &'static str,
    pub hint: &'static str,
    /// 沒有設定過時要不要送。
    pub default: bool,
}

pub const CATEGORIES: [(&str, &str); 4] = [("system", "系統"), ("security", "安全"), ("content", "內容"), ("members", "成員")];

const fn event(key: &'static str, category: &'static str, label: &'static str, hint: &'static str, default: bool) -> Event {
    Event { key, category, label, hint, default }
}

pub const EVENTS: [Event; 13] = [
    event("backup_failed", "system", "備份失敗", "排程或手動備份沒有完成", true),
    event("disk_low", "system", "硬碟剩餘空間不足", "低於上傳保留空間的兩倍時", true),
    event("backup_worker_down", "system", "backup 服務停止回應", "超過兩分鐘沒有回報", true),
    event("backup_overdue", "system", "太久沒有成功備份", "自動備份超過兩個週期沒有成功", true),
    event("backup_done", "system", "備份完成", "每次備份成功都通知", false),
    event("site_operation_done", "system", "還原或重設網站完成", "包括失敗時自動換回", false),
    event("admin_added", "security", "有人被設成管理員", "包括首次設定精靈接手的管理員", true),
    event("mfa_disabled", "security", "有人關閉了雙因素驗證", "本人關閉或管理員重設", true),
    event("login_failures", "security", "登入連續失敗", "同一個帳號 10 分鐘內失敗 5 次", true),
    event("comment_new", "content", "公開站有新留言", "暱稱、文章與留言內容；待審核的可以直接核准或刪除", true),
    event("document_created", "content", "有人新增了文件", "標題、集合與連結", false),
    event("publication_changed", "content", "公開文章上線或下線", "標題與公開網址", false),
    event("member_activated", "members", "新成員啟用了帳號", "名稱與角色", false),
];

pub fn event_of(key: &str) -> Option<&'static Event> {
    EVENTS.iter().find(|event| event.key == key)
}

/// 這兩類的事自己做的時候不通知自己，除非開了「自己做的也通知我」。
const PERSONAL: [&str; 2] = ["content", "members"];
pub const COMMENT: &str = "comment_new";

const REVIEW_PAGE: &str = "/app/admin/comments/";
pub const WAITING: &str = "新留言，等你審核";
const LINK_TEXT: &str = "到網站查看";
/// 10 分鐘內前 5 則逐則通知，其餘等時間到了合成一則。
const WINDOW_MINUTES: i64 = 10;
const EACH: i32 = 5;

/// 資料庫只存到微秒；先去掉其餘的，之後才能比對是不是同一個時間。
pub fn now() -> DateTime<Utc> {
    Utc::now().trunc_subsecs(6)
}

#[derive(FromRow, Default)]
pub struct Switches {
    events: Json<Map<String, Value>>,
    pub include_own: bool,
}

impl Switches {
    pub async fn current(db: &mut PgConnection) -> sqlx::Result<Self> {
        let sql = "SELECT events, include_own FROM messaging_notificationsettings WHERE id = 1";
        Ok(sqlx::query_as(sql).fetch_optional(db).await?.unwrap_or_default())
    }

    pub fn is_on(&self, event: &str) -> bool {
        let default = event_of(event).is_some_and(|event| event.default);
        self.events.get(event).and_then(Value::as_bool).unwrap_or(default)
    }
}

pub async fn enabled(db: &mut PgConnection, event: &str) -> sqlx::Result<bool> {
    Ok(Switches::current(db).await?.is_on(event))
}

/// 開關通知，並記進稽核。
pub async fn switch(db: &mut PgConnection, actor: Uuid, wanted: &[(String, bool)], include_own: Option<bool>) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO messaging_notificationsettings (id, events, include_own) VALUES (1, '{}', false) ON CONFLICT DO NOTHING")
        .execute(&mut *db)
        .await?;
    let mut switches: Switches = sqlx::query_as("SELECT events, include_own FROM messaging_notificationsettings WHERE id = 1 FOR UPDATE")
        .fetch_one(&mut *db)
        .await?;
    let before: Vec<bool> = EVENTS.iter().map(|event| switches.is_on(event.key)).collect();
    for (event, on) in wanted {
        switches.events.insert(event.clone(), json!(on));
    }
    switches.include_own = include_own.unwrap_or(switches.include_own);
    sqlx::query(
        "UPDATE messaging_notificationsettings SET events = $1, include_own = $2, updated_at = now(), updated_by_id = $3 WHERE id = 1",
    )
    .bind(&switches.events)
    .bind(switches.include_own)
    .bind(actor)
    .execute(&mut *db)
    .await?;
    let after = EVENTS.iter().map(|event| (event.key, switches.is_on(event.key)));
    let changed: Map<String, Value> =
        after.zip(before).filter(|((_, on), was_on)| on != was_on).map(|((key, on), _)| (key.into(), json!(on))).collect();
    users::audit(db, "notifications_updated", actor, Some(actor), json!({ "changed": changed, "include_own": switches.include_own })).await
}

pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#x27;")
}

/// 一則訊息：粗體的標題、內容和一個連到本站的連結。
pub struct Message {
    pub title: String,
    pub body: String,
    /// 本站的路徑；空的就沒有連結。
    pub url: String,
    pub link: &'static str,
    /// 訊息下面的按鈕。
    pub markup: Option<Value>,
    /// 管理中心看到的一行；空的就用標題和內容。
    pub summary: String,
}

impl Message {
    pub fn new(title: impl Into<String>, body: impl Into<String>, url: impl Into<String>) -> Message {
        Message {
            title: title.into(),
            body: body.into(),
            url: url.into(),
            link: "開啟 Knowledge Hub",
            markup: None,
            summary: String::new(),
        }
    }

    pub fn link(mut self, link: &'static str) -> Message {
        self.link = link;
        self
    }

    /// Telegram 的 HTML；內容裡的符號都換成純文字。
    pub fn html(&self) -> String {
        let mut lines = vec![format!("<b>{}</b>", escape(&self.title))];
        if !self.body.is_empty() {
            lines.push(escape(&self.body));
        }
        if !self.url.is_empty() {
            let origin = ORIGIN.get().map_or("", String::as_str);
            lines.push(format!("<a href=\"{}\">{}</a>", escape(&format!("{origin}{}", self.url)), escape(self.link)));
        }
        lines.join("\n")
    }

    fn summary(&self) -> String {
        let whole = match (self.summary.as_str(), self.body.as_str()) {
            ("", "") => self.title.clone(),
            ("", body) => format!("{}：{body}", self.title),
            (summary, _) => summary.to_string(),
        };
        whole.chars().take(200).collect()
    }
}

/// 排一則訊息給一個聊天室，不看開關。
pub async fn queue(db: &mut PgConnection, user: impl Into<Option<Uuid>>, chat: i64, event: &str, message: &Message) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO messaging_outbox (user_id, chat_id, event, summary, text, markup, status, attempts, next_attempt_at, error, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, 'pending', 0, clock_timestamp(), '', clock_timestamp())",
    )
    .bind(user.into())
    .bind(chat)
    .bind(event)
    .bind(message.summary())
    .bind(message.html())
    .bind(&message.markup)
    .execute(db)
    .await?;
    Ok(())
}

/// 排給每一位連結了 Telegram 的管理員。
pub async fn notify(db: &mut PgConnection, event: &str, message: Message, actor: Option<Uuid>) -> sqlx::Result<()> {
    let switches = Switches::current(db).await?;
    if !switches.is_on(event) {
        return Ok(());
    }
    let is_personal = event_of(event).is_some_and(|event| PERSONAL.contains(&event.category));
    let skipped = actor.filter(|_| is_personal && !switches.include_own);
    let links: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT l.user_id, l.chat_id FROM messaging_telegramlink l JOIN users_user u ON u.id = l.user_id
         WHERE u.is_active AND u.role = 'admin' AND ($1::uuid IS NULL OR l.user_id <> $1)",
    )
    .bind(skipped)
    .fetch_all(&mut *db)
    .await?;
    for (user, chat) in links {
        queue(db, user, chat, event, &message).await?;
    }
    Ok(())
}

// ---- 狀況的開始和結束 ------------------------------------------------------------------------

async fn lock_alert(db: &mut PgConnection, key: &str) -> sqlx::Result<(bool, Option<DateTime<Utc>>)> {
    sqlx::query("INSERT INTO messaging_alertstate (key, active, count) VALUES ($1, false, 0) ON CONFLICT DO NOTHING")
        .bind(key)
        .execute(&mut *db)
        .await?;
    sqlx::query_as("SELECT active, notified_at FROM messaging_alertstate WHERE key = $1 FOR UPDATE").bind(key).fetch_one(db).await
}

/// 開始有狀況時只送一次，直到恢復。
pub async fn raise(db: &mut PgConnection, alert: &str, event: &str, message: Message) -> sqlx::Result<()> {
    if lock_alert(db, alert).await?.0 {
        return Ok(());
    }
    sqlx::query("UPDATE messaging_alertstate SET active = true, since = now(), notified_at = now() WHERE key = $1")
        .bind(alert)
        .execute(&mut *db)
        .await?;
    notify(db, event, message, None).await
}

pub async fn resolve(db: &mut PgConnection, alert: &str, event: &str, mut message: Message) -> sqlx::Result<()> {
    let sql = "UPDATE messaging_alertstate SET active = false, notified_at = now() WHERE key = $1 AND active";
    if sqlx::query(sql).bind(alert).execute(&mut *db).await?.rows_affected() == 0 {
        return Ok(());
    }
    message.title = format!("已恢復：{}", message.title);
    notify(db, event, message, None).await
}

/// 會重複發生的事，一段時間內最多通知一次。
async fn notify_at_most(db: &mut PgConnection, alert: &str, every: Duration, event: &str, message: Message) -> sqlx::Result<()> {
    let now = Utc::now();
    if lock_alert(db, alert).await?.1.is_some_and(|last| now - last < every) {
        return Ok(());
    }
    sqlx::query("UPDATE messaging_alertstate SET notified_at = $2 WHERE key = $1").bind(alert).bind(now).execute(&mut *db).await?;
    notify(db, event, message, None).await
}

// ---- 哪些事要通知 ---------------------------------------------------------------------------

/// 排不進佇列時只寫進記錄，不影響網站正在做的事。
macro_rules! safely {
    ($db:expr, $what:literal, |$part:ident| $job:expr) => {{
        let mut $part = $db.begin().await?;
        match $job.await {
            Ok(()) => $part.commit().await,
            Err(error) => {
                eprintln!("無法排入{}的通知：{error}", $what);
                $part.rollback().await
            }
        }
    }};
}

const AUDIT: &str = "/app/admin/audit/";

async fn name_and_role(db: &mut PgConnection, user: Option<Uuid>) -> sqlx::Result<(String, String)> {
    let found: Option<(String, String)> =
        sqlx::query_as("SELECT coalesce(nullif(display_name, ''), username), role FROM users_user WHERE id = $1")
            .bind(user)
            .fetch_optional(db)
            .await?;
    Ok(found.unwrap_or(("指令".into(), String::new())))
}

/// 記進稽核的事裡，管理員、雙因素驗證和新成員要通知。
pub async fn audited(db: &mut PgConnection, action: &str, target: Uuid, actor: Option<Uuid>, details: &Value) -> sqlx::Result<()> {
    let becomes_admin = action == "role_changed" && details["role"] == "admin" && details["old_role"] != "admin";
    let watched = ["admin_bootstrapped", "setup_takeover", "mfa_disabled", "mfa_admin_reset", "mfa_command_reset", "activated"];
    if !becomes_admin && !watched.contains(&action) {
        return Ok(());
    }
    safely!(db, "帳號變更", |part| announce_audit(&mut part, action, target, actor))
}

async fn announce_audit(db: &mut PgConnection, action: &str, target: Uuid, actor: Option<Uuid>) -> sqlx::Result<()> {
    let (name, role) = name_and_role(db, Some(target)).await?;
    let (by, _) = name_and_role(db, actor).await?;
    let page = format!("/app/admin/members/{target}/");
    let new_admin = "有人被設成管理員";
    match action {
        "role_changed" => notify(db, "admin_added", Message::new(new_admin, format!("{name} 由 {by} 設成管理員。"), page), None).await,
        "admin_bootstrapped" => {
            notify(db, "admin_added", Message::new(new_admin, format!("{name}（首次設定精靈建立）。"), page), None).await
        }
        "setup_takeover" => notify(db, "admin_added", Message::new(new_admin, format!("{name}（從備份還原後接手）。"), page), None).await,
        "activated" => {
            let role = Role::of(&role).map_or("", Role::label);
            let message = Message::new("新成員啟用了帳號", format!("{name}（{role}）。"), page);
            notify(db, "member_activated", message, Some(target)).await
        }
        _ => {
            let how = match action {
                "mfa_disabled" => "本人關閉了自己的雙因素驗證".to_string(),
                "mfa_admin_reset" => format!("的雙因素驗證被 {by} 重設"),
                _ => "的雙因素驗證在主機上用指令重設".to_string(),
            };
            let message = Message::new("有人關閉了雙因素驗證", format!("{name} {how}。"), AUDIT);
            notify_at_most(db, &format!("mfa:{target}"), Duration::minutes(2), "mfa_disabled", message).await
        }
    }
}

/// 有人新增了文件。
pub async fn document_created(db: &mut PgConnection, id: Uuid) -> sqlx::Result<()> {
    safely!(db, "新文件", |part| announce_document(&mut part, id))
}

async fn announce_document(db: &mut PgConnection, id: Uuid) -> sqlx::Result<()> {
    let (title, creator, category): (String, Option<Uuid>, Option<String>) = sqlx::query_as(
        "SELECT d.title, d.created_by_id, c.name FROM documents_document d LEFT JOIN documents_category c ON c.id = d.category_id WHERE d.id = $1",
    )
    .bind(id)
    .fetch_one(&mut *db)
    .await?;
    let (name, _) = name_and_role(db, creator).await?;
    let place = category.map_or(String::new(), |name| format!("，在「{name}」"));
    let message = Message::new("新文件", format!("〈{title}〉由 {name} 新增{place}。"), format!("/app/docs/{id}/")).link("開啟文件");
    notify(db, "document_created", message, creator).await
}

/// 公開文章上線或下線。
pub async fn publication_changed(db: &mut PgConnection, document: Uuid, title: &str, actor: Uuid, is_public: bool) -> sqlx::Result<()> {
    safely!(db, "公開文章", |part| announce_publication(&mut part, document, title, actor, is_public))
}

async fn announce_publication(db: &mut PgConnection, id: Uuid, title: &str, actor: Uuid, is_public: bool) -> sqlx::Result<()> {
    let (name, _) = name_and_role(db, Some(actor)).await?;
    let message = if is_public {
        Message::new("公開文章上線", format!("〈{title}〉由 {name} 公開。"), format!("/articles/{id}/")).link("開啟公開文章")
    } else {
        Message::new("公開文章下線", format!("〈{title}〉由 {name} 取消公開。"), format!("/app/docs/{id}/")).link("開啟文件")
    };
    notify(db, "publication_changed", message, Some(actor)).await
}

/// 登入失敗：同一個帳號 10 分鐘內第 5 次時通知，之後一小時內不再通知。沒有這個帳號就不算。
pub async fn login_failed(db: &mut PgConnection, name: &str, address: &str) -> sqlx::Result<()> {
    safely!(db, "登入失敗", |part| count_failure(&mut part, name, address))
}

async fn count_failure(db: &mut PgConnection, name: &str, address: &str) -> sqlx::Result<()> {
    let user: Option<User> =
        sqlx::query_as("SELECT * FROM users_user WHERE upper(email) = upper($1) OR upper(username) = upper($1) ORDER BY id LIMIT 1")
            .bind(name)
            .fetch_optional(&mut *db)
            .await?;
    let Some(user) = user else { return Ok(()) };
    let key = format!("login:{}", user.id);
    lock_alert(db, &key).await?;
    let count: i32 = sqlx::query_scalar(
        "UPDATE messaging_alertstate SET count = CASE WHEN window_start >= $2 - interval '10 minutes' THEN count + 1 ELSE 1 END,
            window_start = CASE WHEN window_start >= $2 - interval '10 minutes' THEN window_start ELSE $2 END WHERE key = $1 RETURNING count",
    )
    .bind(key)
    .bind(Utc::now())
    .fetch_one(&mut *db)
    .await?;
    if count != 5 {
        return Ok(());
    }
    let from = if address.is_empty() { String::new() } else { format!("，來源 IP {address}") };
    let body = format!("{} 的帳號在 10 分鐘內登入失敗 {count} 次{from}。", user.name());
    let key = format!("login-notified:{}", user.id);
    notify_at_most(db, &key, Duration::hours(1), "login_failures", Message::new("登入連續失敗", body, AUDIT)).await
}

// ---- 新留言 --------------------------------------------------------------------------------

#[derive(FromRow)]
struct Comment {
    document_id: Uuid,
    title: String,
    text: String,
    status: String,
    is_deleted: bool,
    user_id: Option<Uuid>,
    role: Option<String>,
    author: String,
    target_author: Option<String>,
    target_text: Option<String>,
}

/// 給管理員看的名字：即使公開站以網站名稱署名，這裡也寫出是誰。
macro_rules! author {
    ($comment:literal, $user:literal) => {
        concat!(
            "CASE WHEN ",
            $user,
            ".id IS NULL THEN coalesce(nullif(",
            $comment,
            ".visitor_name, ''), '訪客')
            ELSE coalesce(nullif(",
            $user,
            ".display_name, ''), ",
            $user,
            ".username)
                || CASE WHEN ",
            $user,
            ".role = 'admin' THEN '（管理員）' ELSE '（成員）' END END"
        )
    };
}

const FIND: &str = concat!(
    "SELECT c.document_id, d.title, c.text, c.status, c.deleted_at IS NOT NULL AS is_deleted, c.user_id, u.role, ",
    author!("c", "u"),
    " AS author, CASE WHEN t.id IS NOT NULL THEN ",
    author!("t", "tu"),
    " END AS target_author, t.text AS target_text
     FROM comments_comment c JOIN documents_document d ON d.id = c.document_id LEFT JOIN users_user u ON u.id = c.user_id
     LEFT JOIN comments_comment t ON t.deleted_at IS NULL
        AND t.id = coalesce(c.reply_to_id, CASE WHEN NOT c.reply_to_deleted THEN c.parent_id END)
     LEFT JOIN users_user tu ON tu.id = t.user_id WHERE c.id = $1"
);

fn clip(text: &str, length: usize) -> String {
    match text.char_indices().nth(length) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

/// 一則留言的說明，通知和按下按鈕之後都用這個。
pub struct Described {
    pub is_pending: bool,
    pub is_deleted: bool,
    first: String,
    body: String,
    url: String,
}

impl Described {
    pub async fn find(db: &mut PgConnection, id: Uuid) -> sqlx::Result<Option<Described>> {
        Ok(sqlx::query_as(FIND).bind(id).fetch_optional(db).await?.map(Described::of))
    }

    fn of(comment: Comment) -> Described {
        let first = format!("{} 在〈{}〉", comment.author, comment.title);
        let mut lines = vec![first.clone()];
        if let (Some(author), Some(text)) = (&comment.target_author, &comment.target_text) {
            lines.push(format!("回覆 {author}：「{}」", clip(&crate::comments::one_line(text), 60)));
        }
        lines.extend([String::new(), clip(&comment.text, 300)]);
        let is_pending = comment.status == "pending";
        let waits = is_pending || comment.is_deleted;
        let url = if waits { REVIEW_PAGE.into() } else { format!("/articles/{}/#comments", comment.document_id) };
        Described { is_pending, is_deleted: comment.is_deleted, first, body: lines.join("\n"), url }
    }

    pub fn message(&self, title: impl Into<String>) -> Message {
        Message::new(title, self.body.as_str(), self.url.as_str()).link(LINK_TEXT)
    }
}

/// 還在等審核的留言才有按鈕。
pub fn buttons(id: Uuid, is_pending: bool) -> Option<Value> {
    let button = |text: &str, action: &str| json!({ "text": text, "callback_data": format!("comment:{action}:{id}") });
    is_pending.then(|| json!({ "inline_keyboard": [[button("核准", "approve"), button("刪除", "delete")]] }))
}

/// 有新留言。
pub async fn comment_added(db: &mut PgConnection, id: Uuid) -> sqlx::Result<()> {
    safely!(db, "新留言", |part| announce(&mut part, id))
}

async fn announce(db: &mut PgConnection, id: Uuid) -> sqlx::Result<()> {
    if !enabled(db, COMMENT).await? {
        return Ok(());
    }
    let comment: Comment = sqlx::query_as(FIND).bind(id).fetch_one(&mut *db).await?;
    // 管理員自己的回覆不佔用次數，才不會擠掉需要他們看的留言。
    if comment.role.as_deref() != Some("admin") && !count_one(db).await? {
        return Ok(());
    }
    let writer = comment.user_id;
    let comment = Described::of(comment);
    let title = if comment.is_pending { WAITING } else { "新留言" };
    let mut message = comment.message(title);
    message.summary = format!("{title}：{}", comment.first.lines().next().unwrap_or(""));
    message.markup = buttons(id, comment.is_pending);
    notify(db, COMMENT, message, writer).await
}

/// 這一則是不是還能單獨通知。
async fn count_one(db: &mut PgConnection) -> sqlx::Result<bool> {
    sqlx::query("INSERT INTO messaging_alertstate (key, active, count) VALUES ('comments:new', false, 0) ON CONFLICT DO NOTHING")
        .execute(&mut *db)
        .await?;
    let (started, mut count): (Option<DateTime<Utc>>, i32) =
        sqlx::query_as("SELECT window_start, count FROM messaging_alertstate WHERE key = 'comments:new' FOR UPDATE")
            .fetch_one(&mut *db)
            .await?;
    let now = now();
    let mut started = started;
    if started.is_some_and(|at| now - at >= Duration::minutes(WINDOW_MINUTES)) {
        summarise_rest(db, count - EACH).await?;
        started = None;
    }
    if started.is_none() {
        (started, count) = (Some(now), 0);
    }
    count += 1;
    sqlx::query("UPDATE messaging_alertstate SET window_start = $1, count = $2 WHERE key = 'comments:new'")
        .bind(started)
        .bind(count)
        .execute(db)
        .await?;
    Ok(count <= EACH)
}

/// messenger 每分鐘檢查一次：10 分鐘到了就送出合成的那一則。
pub async fn flush_comments(db: &mut PgConnection) -> sqlx::Result<()> {
    let count: Option<i32> = sqlx::query_scalar(
        "SELECT count FROM messaging_alertstate WHERE key = 'comments:new' AND window_start <= now() - interval '10 minutes' FOR UPDATE",
    )
    .fetch_optional(&mut *db)
    .await?;
    let Some(count) = count else { return Ok(()) };
    sqlx::query("UPDATE messaging_alertstate SET window_start = NULL, count = 0 WHERE key = 'comments:new'").execute(&mut *db).await?;
    summarise_rest(db, count - EACH).await
}

/// 時間到了：沒有單獨通知的合成一則。
async fn summarise_rest(db: &mut PgConnection, more: i32) -> sqlx::Result<()> {
    if more <= 0 {
        return Ok(());
    }
    let waiting: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM comments_comment c JOIN documents_document d ON d.id = c.document_id
         WHERE c.status = 'pending' AND c.deleted_at IS NULL AND NOT d.is_trashed",
    )
    .fetch_one(&mut *db)
    .await?;
    let title = format!("另外還有 {more} 則新留言");
    let (body, url) = if waiting > 0 {
        (format!("短時間內留言較多，沒有逐則通知。目前共有 {waiting} 則待審核。"), REVIEW_PAGE.to_string())
    } else {
        ("短時間內留言較多，沒有逐則通知。目前沒有待審核的留言。".to_string(), format!("{REVIEW_PAGE}?tab=approved"))
    };
    notify(db, COMMENT, Message::new(title, body, url).link(LINK_TEXT), None).await
}
