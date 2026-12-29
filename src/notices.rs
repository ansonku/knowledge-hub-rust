//! 通知管理員的 Telegram 訊息。這裡只排進佇列（messaging_outbox），由 messenger 服務送出。對應 messaging/notify.py 與 comments.py。

use chrono::{DateTime, Duration, SubsecRound, Utc};
use serde_json::{Map, Value, json};
use sqlx::{Connection, FromRow, PgConnection, types::Json};
use uuid::Uuid;

use crate::{App, users};

/// 每種通知和預設要不要送。順序和 Django 版相同。
const EVENTS: [(&str, bool); 13] = [
    ("backup_failed", true),
    ("disk_low", true),
    ("backup_worker_down", true),
    ("backup_overdue", true),
    ("backup_done", false),
    ("site_operation_done", false),
    ("admin_added", true),
    ("mfa_disabled", true),
    ("login_failures", true),
    ("comment_new", true),
    ("document_created", false),
    ("publication_changed", false),
    ("member_activated", false),
];
/// 這些事自己做的時候不通知自己，除非開了「自己做的也通知我」。
const PERSONAL: [&str; 4] = ["comment_new", "document_created", "publication_changed", "member_activated"];
pub const COMMENT: &str = "comment_new";

const REVIEW_PAGE: &str = "/app/admin/comments/";
const LINK_TEXT: &str = "到網站查看";
/// 10 分鐘內前 5 則逐則通知，其餘等時間到了合成一則。
const WINDOW_MINUTES: i64 = 10;
const EACH: i32 = 5;

/// 資料庫只存到微秒；先去掉其餘的，之後才能比對是不是同一個時間。
pub fn now() -> DateTime<Utc> {
    Utc::now().trunc_subsecs(6)
}

#[derive(FromRow, Default)]
struct Switches {
    events: Json<Map<String, Value>>,
    include_own: bool,
}

impl Switches {
    async fn current(db: &mut PgConnection) -> sqlx::Result<Self> {
        let sql = "SELECT events, include_own FROM messaging_notificationsettings WHERE id = 1";
        Ok(sqlx::query_as(sql).fetch_optional(db).await?.unwrap_or_default())
    }

    fn is_on(&self, event: &str) -> bool {
        let default = EVENTS.iter().any(|&(name, on)| name == event && on);
        self.events.get(event).and_then(Value::as_bool).unwrap_or(default)
    }
}

pub async fn enabled(db: &mut PgConnection, event: &str) -> sqlx::Result<bool> {
    Ok(Switches::current(db).await?.is_on(event))
}

/// 開關一種通知，並記進稽核。
pub async fn switch(db: &mut PgConnection, actor: Uuid, event: &str, on: bool) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO messaging_notificationsettings (id, events, include_own) VALUES (1, '{}', false) ON CONFLICT DO NOTHING")
        .execute(&mut *db)
        .await?;
    let mut switches: Switches = sqlx::query_as("SELECT events, include_own FROM messaging_notificationsettings WHERE id = 1 FOR UPDATE")
        .fetch_one(&mut *db)
        .await?;
    let was_on = switches.is_on(event);
    switches.events.insert(event.into(), json!(on));
    sqlx::query("UPDATE messaging_notificationsettings SET events = $1, updated_at = now(), updated_by_id = $2 WHERE id = 1")
        .bind(&switches.events)
        .bind(actor)
        .execute(&mut *db)
        .await?;
    let changed = if was_on == on { json!({}) } else { json!({ event: on }) };
    users::audit(db, "notifications_updated", actor, Some(actor), json!({ "changed": changed, "include_own": switches.include_own })).await
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#x27;")
}

struct Message<'a> {
    title: &'a str,
    body: String,
    /// 本站的路徑。
    url: String,
    markup: Option<Value>,
    summary: String,
}

/// 排給每一位連結了 Telegram 的管理員。
async fn notify(app: &App, db: &mut PgConnection, event: &str, message: Message<'_>, actor: Option<Uuid>) -> sqlx::Result<()> {
    let switches = Switches::current(db).await?;
    if !switches.is_on(event) {
        return Ok(());
    }
    let skipped = actor.filter(|_| PERSONAL.contains(&event) && !switches.include_own);
    let text = format!(
        "<b>{}</b>\n{}\n<a href=\"{}{}\">{LINK_TEXT}</a>",
        escape(message.title),
        escape(&message.body),
        escape(&app.config.public_origin),
        escape(&message.url)
    );
    sqlx::query(
        "INSERT INTO messaging_outbox (user_id, chat_id, event, summary, text, markup, status, attempts, next_attempt_at, error, created_at)
         SELECT l.user_id, l.chat_id, $1, $2, $3, $4, 'pending', 0, now(), '', now()
         FROM messaging_telegramlink l JOIN users_user u ON u.id = l.user_id
         WHERE u.is_active AND u.role = 'admin' AND ($5::uuid IS NULL OR l.user_id <> $5)",
    )
    .bind(event)
    .bind(message.summary.chars().take(200).collect::<String>())
    .bind(text)
    .bind(message.markup)
    .bind(skipped)
    .execute(db)
    .await?;
    Ok(())
}

// ---- 新留言 --------------------------------------------------------------------------------

#[derive(FromRow)]
struct Comment {
    document_id: Uuid,
    title: String,
    text: String,
    status: String,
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
    "SELECT c.document_id, d.title, c.text, c.status, c.user_id, u.role, ",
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

/// 有新留言。排不進佇列時只寫進記錄，不影響留言本身。
pub async fn comment_added(app: &App, db: &mut PgConnection, id: Uuid) -> sqlx::Result<()> {
    let mut part = db.begin().await?;
    match announce(app, &mut part, id).await {
        Ok(()) => part.commit().await,
        Err(error) => {
            eprintln!("無法排入新留言的通知：{error}");
            part.rollback().await
        }
    }
}

async fn announce(app: &App, db: &mut PgConnection, id: Uuid) -> sqlx::Result<()> {
    if !enabled(db, COMMENT).await? {
        return Ok(());
    }
    let comment: Comment = sqlx::query_as(FIND).bind(id).fetch_one(&mut *db).await?;
    // 管理員自己的回覆不佔用次數，才不會擠掉需要他們看的留言。
    if comment.role.as_deref() != Some("admin") && !count_one(app, db).await? {
        return Ok(());
    }
    let waits = comment.status == "pending";
    let title = if waits { "新留言，等你審核" } else { "新留言" };
    let first = format!("{} 在〈{}〉", comment.author, comment.title);
    let mut lines = vec![first.clone()];
    if let (Some(author), Some(text)) = (&comment.target_author, &comment.target_text) {
        lines.push(format!("回覆 {author}：「{}」", clip(&crate::comments::one_line(text), 60)));
    }
    lines.extend([String::new(), clip(&comment.text, 300)]);
    let button = |text: &str, action: &str| json!({ "text": text, "callback_data": format!("comment:{action}:{id}") });
    let message = Message {
        title,
        body: lines.join("\n"),
        url: if waits { REVIEW_PAGE.into() } else { format!("/articles/{}/#comments", comment.document_id) },
        markup: waits.then(|| json!({ "inline_keyboard": [[button("核准", "approve"), button("刪除", "delete")]] })),
        summary: format!("{title}：{}", first.lines().next().unwrap_or("")),
    };
    notify(app, db, COMMENT, message, comment.user_id).await
}

/// 這一則是不是還能單獨通知。
async fn count_one(app: &App, db: &mut PgConnection) -> sqlx::Result<bool> {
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
        summarise_rest(app, db, count - EACH).await?;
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

/// 時間到了：沒有單獨通知的合成一則。
async fn summarise_rest(app: &App, db: &mut PgConnection, more: i32) -> sqlx::Result<()> {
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
    let summary = format!("{title}：{body}");
    notify(app, db, COMMENT, Message { title: &title, body, url, markup: None, summary }, None).await
}
