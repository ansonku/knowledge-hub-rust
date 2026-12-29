//! messenger 服務：送出排好的訊息，並接收大家傳給 bot 的訊息。對應 messaging/service.py 與 linking.py。
//! 執行：km-rust messenger。同一個 bot 只能有一個程式接收，所以執行時握著資料庫的鎖。

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use chrono::{DateTime, Duration as Span, Utc};
use serde_json::{Map, Value, json};
use sqlx::{Connection, FromRow, PgConnection, types::Json};
use uuid::Uuid;

use crate::{
    App, backups,
    chat::{self, Link},
    comment_review, comments,
    messaging::{self, Token},
    mistakes,
    notices::{self, Message},
    quota::LEAST_FREE,
    telegram::{Client, Failure},
    text::is_space,
    users::{User, audit},
    web::Error,
};

const LOCK: i64 = 0x4B48_4D53; // "KHMS"，和 Django 版同一把
/// 沒有新訊息時，一次等幾秒。
const POLL: u64 = 10;
const BATCH: i64 = 20;
/// 第幾次失敗之後等幾分鐘；用完就不再送。
const BACKOFF: [i64; 5] = [1, 5, 30, 120, 360];
/// 沒有綁定的帳號：每天回覆一次，每分鐘最多算 20 則。
const STRANGER_PER_MINUTE: u32 = 20;
const STRANGER_REPLY: &str = "這個 bot 不對外開放。";
const HELP: &str =
    "直接傳相片，就會加到目前的相簿（以「檔案」方式傳送可保留原圖）。\n/album　切換相簿，或建立新相簿\n/album 關鍵字　搜尋相簿";
const HELP_MISTAKES: &str = "\n/mistake　改放進錯題本，一張就是一題\n/mistake 關鍵字　搜尋錯題本";

#[derive(Default)]
struct Stranger {
    replied: Option<DateTime<Utc>>,
    minute: String,
    count: u32,
}

#[derive(FromRow)]
struct Waiting {
    id: i64,
    chat_id: i64,
    event: String,
    text: String,
    markup: Option<Json<Value>>,
    attempts: i16,
    /// 收件人還是管理員，也還綁定著這個聊天室。
    is_linked: bool,
}

/// 傳訊息來的人，由 Telegram 提供，本人不能偽造編號。
struct Sender {
    id: i64,
    chat: i64,
    name: String,
    username: String,
}

impl Sender {
    fn of(person: &Value, chat: &Value) -> Option<Sender> {
        let text = |name: &str| person[name].as_str().unwrap_or("").to_string();
        let name = [text("first_name"), text("last_name")].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ");
        let number = |value: &Value| value["id"].as_i64().filter(|&id| id != 0);
        Some(Sender { id: number(person)?, chat: number(chat)?, name, username: text("username") })
    }

    fn label(&self) -> String {
        match (self.name.as_str(), self.username.as_str()) {
            (name, "") => name.into(),
            ("", username) => format!("@{username}"),
            (name, username) => format!("{name}・@{username}"),
        }
    }
}

struct Messenger {
    app: App,
    client: Option<Client>,
    token: String,
    bot: String,
    lock: Option<PgConnection>,
    strangers: HashMap<i64, Stranger>,
    timers: HashMap<&'static str, Instant>,
}

pub async fn run(app: App) -> Result<(), Error> {
    let mut messenger = Messenger {
        app,
        client: None,
        token: String::new(),
        bot: String::new(),
        lock: None,
        strangers: HashMap::new(),
        timers: HashMap::new(),
    };
    println!("messenger 服務已啟動");
    loop {
        if !messenger.acquire().await {
            println!("另一個 messenger 正在執行，30 秒後再試");
            pause(30).await;
        } else if let Err(error) = messenger.step().await {
            // 資料庫重新啟動或還原時會暫時連不上，之後再試。
            eprintln!("這一輪沒有完成：{error:?}");
            pause(5).await;
        }
    }
}

async fn pause(seconds: u64) {
    tokio::time::sleep(Duration::from_secs(seconds)).await;
}

fn hour_key(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%dT%H").to_string()
}

/// 第一個空白前後的兩段。
fn halves(text: &str) -> (&str, &str) {
    text.split_once(is_space).map_or((text, ""), |(first, rest)| (first, rest.trim_start_matches(is_space)))
}

impl Messenger {
    /// 用自己的連線握著鎖；連線斷了鎖就沒了，要重新取得。
    async fn acquire(&mut self) -> bool {
        if let Some(lock) = &mut self.lock {
            if lock.ping().await.is_ok() {
                return true;
            }
            self.lock = None;
        }
        let Ok(connection) = self.app.pool.acquire().await else { return false };
        let mut connection = connection.detach();
        let held = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)").bind(LOCK).fetch_one(&mut connection).await;
        if matches!(held, Ok(true)) {
            self.lock = Some(connection);
        }
        self.lock.is_some()
    }

    fn is_due(&mut self, name: &'static str, seconds: u64) -> bool {
        let now = Instant::now();
        let is_due = self.timers.get(name).is_none_or(|last| now - *last >= Duration::from_secs(seconds));
        if is_due {
            self.timers.insert(name, now);
        }
        is_due
    }

    async fn step(&mut self) -> Result<(), Error> {
        if self.is_due("heartbeat", 15) {
            sqlx::query(
                "INSERT INTO messaging_messengerstate (id, seen_at, update_offset, offset_bot, ignored, bot_status, last_error)
                 VALUES (1, now(), 0, '', '{}', '', '') ON CONFLICT (id) DO UPDATE SET seen_at = now()",
            )
            .execute(&self.app.pool)
            .await?;
        }
        if self.is_due("checks", 60) {
            self.check().await;
        }
        if self.is_due("housekeeping", 3600) {
            self.housekeeping().await?;
        }
        // 管理員可能換了或移除了 token，所以定期重新讀取。
        if self.is_due("reload", 30) {
            self.reload().await?;
        }
        if self.client.is_none() {
            pause(1).await;
            return Ok(());
        }
        self.send_due().await?;
        self.receive().await?;
        match &self.client {
            Some(client) => chat::flush(&self.app, client, None).await,
            None => Ok(()),
        }
    }

    async fn status(&self, status: &str, error: &str) -> sqlx::Result<()> {
        sqlx::query("UPDATE messaging_messengerstate SET bot_status = $1, last_error = left($2, 500) WHERE id = 1")
            .bind(status)
            .bind(error)
            .execute(&self.app.pool)
            .await
            .map(drop)
    }

    async fn disconnect(&mut self, status: &str, error: &str) -> sqlx::Result<()> {
        self.client = None;
        self.status(status, error).await
    }

    async fn reload(&mut self) -> Result<(), Error> {
        let token = Token::current(&self.app).await?;
        let Some(value) = token.value else { return Ok(self.disconnect(token.state, "").await?) };
        if self.client.is_some() && value == self.token {
            return Ok(());
        }
        let client = Client::new(&self.app, &value);
        let bot = match client.name().await {
            Ok(bot) => bot.unwrap_or_default(),
            Err(failure) => {
                let status = if failure.status == 401 { "invalid" } else { "error" };
                return Ok(self.disconnect(status, &failure.description).await?);
            }
        };
        // token 來自環境變數時，現在才知道 bot 的名稱。
        sqlx::query(
            "INSERT INTO messaging_telegramconfig (id, token_encrypted, token_tail, bot_username, uploads_enabled) VALUES (1, '', '', $1, true)
             ON CONFLICT (id) DO UPDATE SET bot_username = excluded.bot_username",
        )
        .bind(&bot)
        .execute(&self.app.pool)
        .await?;
        println!("已連線到 bot @{bot}");
        (self.client, self.token, self.bot) = (Some(client), value, bot);
        Ok(self.status("ok", "").await?)
    }

    // ---- 送出 ----------------------------------------------------------------------------------

    async fn send_due(&mut self) -> Result<(), Error> {
        self.drop_former_admins().await?;
        let due: Vec<Waiting> = sqlx::query_as(
            "SELECT o.id, o.chat_id, o.event, o.text, o.markup, o.attempts, EXISTS (
                SELECT 1 FROM messaging_telegramlink l WHERE l.user_id = o.user_id AND l.chat_id = o.chat_id) AS is_linked
             FROM messaging_outbox o WHERE o.status = 'pending' AND o.next_attempt_at <= now() ORDER BY o.created_at LIMIT $1",
        )
        .bind(BATCH)
        .fetch_all(&self.app.pool)
        .await?;
        for message in due {
            let Some(client) = &self.client else { break };
            // 事件只送給管理員；解除綁定這類服務訊息一定要送。
            if notices::event_of(&message.event).is_some() && !message.is_linked {
                self.settle(&message, "failed", "收件人已不是管理員或已解除綁定", None).await?;
                continue;
            }
            match client.send(message.chat_id, &message.text, message.markup.as_ref().map(|markup| &markup.0)).await {
                Ok(()) => {
                    let sql = "UPDATE messaging_outbox SET status = 'sent', error = '', sent_at = now() WHERE id = $1";
                    sqlx::query(sql).bind(message.id).execute(&self.app.pool).await?;
                }
                // token 不能用了：訊息留著，等 token 恢復。
                Err(failure) if failure.status == 401 => self.disconnect("invalid", &failure.description).await?,
                Err(failure) => self.failed(message, failure).await?,
            }
        }
        Ok(())
    }

    async fn failed(&self, mut message: Waiting, failure: Failure) -> sqlx::Result<()> {
        let error = if failure.description.is_empty() { failure.status.to_string() } else { failure.description };
        // 對方封鎖了 bot 或從來沒有開始對話，再試也沒有用。
        if matches!(failure.status, 400 | 403) {
            return self.settle(&message, "failed", &error, None).await;
        }
        if let Some(seconds) = failure.retry_after.filter(|&seconds| seconds != 0) {
            return self.settle(&message, "pending", &error, Some(Span::seconds(seconds))).await;
        }
        message.attempts += 1;
        let wait = BACKOFF.get(message.attempts as usize - 1).map(|&minutes| Span::minutes(minutes));
        self.settle(&message, if wait.is_some() { "pending" } else { "failed" }, &error, wait).await
    }

    async fn settle(&self, message: &Waiting, status: &str, error: &str, wait: Option<Span>) -> sqlx::Result<()> {
        sqlx::query(
            "UPDATE messaging_outbox SET status = $2, error = left($3, 500), attempts = $4, next_attempt_at = coalesce($5, next_attempt_at)
             WHERE id = $1",
        )
        .bind(message.id)
        .bind(status)
        .bind(error)
        .bind(message.attempts)
        .bind(wait.map(|wait| Utc::now() + wait))
        .execute(&self.app.pool)
        .await
        .map(drop)
    }

    /// 停用或不再是管理員的帳號會解除綁定。
    async fn drop_former_admins(&self) -> sqlx::Result<()> {
        let former: Vec<Uuid> = sqlx::query_scalar(
            "SELECT l.user_id FROM messaging_telegramlink l JOIN users_user u ON u.id = l.user_id WHERE NOT u.is_active OR u.role <> 'admin'",
        )
        .fetch_all(&self.app.pool)
        .await?;
        for user in former {
            let mut db = self.app.pool.begin().await?;
            messaging::unlink(&mut db, user, None, "not_admin").await?;
            db.commit().await?;
        }
        Ok(())
    }

    // ---- 接收 ----------------------------------------------------------------------------------

    async fn receive(&mut self) -> Result<(), Error> {
        let Some(client) = self.client.clone() else { return Ok(()) };
        let (offset, bot, status): (i64, String, String) =
            sqlx::query_as("SELECT update_offset, offset_bot, bot_status FROM messaging_messengerstate WHERE id = 1")
                .fetch_one(&self.app.pool)
                .await?;
        let mut offset = if bot == self.bot { offset } else { 0 };
        // 一起傳的照片在最後一張的幾秒後加入，有照片在等時就不要等太久。
        let wait = if chat::is_waiting(&self.app).await? { 1 } else { POLL };
        let updates = match client.updates(offset, wait).await {
            Ok(updates) => updates,
            Err(failure) if failure.status == 401 => return Ok(self.disconnect("invalid", &failure.description).await?),
            Err(failure) => {
                let is_taken = failure.status == 409;
                let taken = "另一個程式正在接收這個 bot 的訊息（開發站和正式站要用不同的 bot）";
                self.status("error", if is_taken { taken } else { &failure.description }).await?;
                pause(if is_taken { POLL } else { 5 }).await;
                return Ok(());
            }
        };
        if status == "error" {
            self.status("ok", "").await?; // 又連得上了，舊的錯誤不要一直留在管理頁
        }
        for update in &updates {
            // 一則有問題不能擋住其他的。
            if let Err(error) = self.handle(&client, update).await {
                eprintln!("略過一則無法處理的訊息：{error:?}");
            }
            offset = update["update_id"].as_i64().unwrap_or(offset) + 1;
        }
        if !updates.is_empty() {
            sqlx::query("UPDATE messaging_messengerstate SET update_offset = $1, offset_bot = $2 WHERE id = 1")
                .bind(offset)
                .bind(&self.bot)
                .execute(&self.app.pool)
                .await?;
        }
        Ok(())
    }

    async fn handle(&mut self, client: &Client, update: &Value) -> Result<(), Error> {
        if update["callback_query"].is_object() {
            return self.handle_button(client, &update["callback_query"]).await;
        }
        let message = &update["message"];
        let Some(sender) = Sender::of(&message["from"], &message["chat"]).filter(|_| message["from"]["is_bot"] != true) else {
            return Ok(());
        };
        if message["chat"]["type"] != "private" {
            return Ok(count_ignored(&self.app).await?);
        }
        let app = &self.app;
        let text = message["text"].as_str().unwrap_or("").trim_matches(is_space);
        let (command, rest) = halves(text);
        let link = Link::of(app, sender.id).await?;
        if text.starts_with("/start") {
            if !rest.is_empty() && redeem(app, rest, &sender).await? {
                return Ok(());
            }
            if let Some(link) = link {
                if !rest.is_empty() {
                    return link.tell(app, "連結已失效", "請回到網站的「系統 › 通知」重新按「綁定我的 Telegram」。").await;
                }
                let name = link.user(app).await?.name().to_string();
                return link.tell(app, "已綁定", format!("這個 Telegram 帳號綁定在 {name}。")).await;
            }
            return self.stranger(&sender).await;
        }
        let Some(link) = link else { return self.stranger(&sender).await };
        if text.starts_with('/') {
            link.cancel_wait(app).await?;
        }
        let short = |text: &str| text.trim_matches(is_space).chars().take(60).collect::<String>();
        if chat::is_media(message) {
            return link.receive(app, message).await;
        }
        if text.starts_with("/album") {
            return link.show_albums(app, &short(rest)).await;
        }
        if matches!(command, "/mistake" | "/mistakes") {
            return link.show_notebooks(app, &short(text.split_once(' ').map_or("", |parts| parts.1))).await;
        }
        if !text.is_empty() && !text.starts_with('/') {
            if link.awaiting == "album_name" {
                link.settle(app, client).await?; // 之後的照片會放進新相簿
            }
            if link.answered(app, text).await? {
                return Ok(());
            }
        }
        let more = if mistakes::is_enabled(app).await? { HELP_MISTAKES } else { "" };
        link.tell(app, "Knowledge Hub", format!("{HELP}{more}")).await
    }

    async fn handle_button(&self, client: &Client, callback: &Value) -> Result<(), Error> {
        let app = &self.app;
        let data = callback["data"].as_str().unwrap_or("");
        let link = match callback["from"]["id"].as_i64() {
            Some(id) if callback["message"]["chat"]["type"] == "private" => Link::of(app, id).await?,
            _ => None,
        };
        let id = if callback["id"].is_null() { &json!("") } else { &callback["id"] };
        let Some(link) = link else {
            let _ = client.answer(id, "").await;
            return Ok(count_ignored(app).await?);
        };
        if let Some(data) = data.strip_prefix("comment:") {
            return self.handle_comment(client, id, &callback["message"], &link, data).await;
        }
        let _ = client.answer(id, "").await;
        match data.split_once(':') {
            Some(("album", "search")) => link.wait_for(app, "album_search").await,
            Some(("album", "new")) => link.wait_for(app, "album_name").await,
            Some(("mistake", "search")) => link.wait_for(app, "mistake_search").await,
            Some(("mistake", book)) => {
                link.settle(app, client).await?;
                link.choose_notebook(app, book).await
            }
            Some(("album", book)) => {
                link.settle(app, client).await?;
                link.choose_album(app, book).await
            }
            Some(("layout", choice)) => {
                let (album, layout) = choice.split_once(':').unwrap_or((choice, ""));
                link.set_layout(app, album, layout).await
            }
            _ => Ok(()),
        }
    }

    /// 留言通知下面的核准、刪除和復原。
    async fn handle_comment(&self, client: &Client, id: &Value, message: &Value, link: &Link, data: &str) -> Result<(), Error> {
        let user = link.user(&self.app).await?;
        let pressed = match comment_review::press(&self.app, &user, data, message["text"].as_str().unwrap_or("")).await {
            Ok(pressed) => pressed,
            Err(error) => {
                let _ = client.answer(id, "無法完成操作，請到網站處理。").await;
                return Err(error);
            }
        };
        let _ = client.answer(id, &pressed.answer).await;
        // 操作已經完成，改不了訊息也沒關係。
        if let Some(text) = &pressed.edited
            && !message["message_id"].is_null()
            && let Err(failure) = client.edit(link.chat_id, &message["message_id"], text, pressed.markup.as_ref()).await
        {
            println!("無法更新留言通知：{}", failure.description);
        }
        Ok(())
    }

    /// 只計數，不存對方傳了什麼。
    async fn stranger(&mut self, sender: &Sender) -> Result<(), Error> {
        let now = Utc::now();
        let seen = self.strangers.entry(sender.id).or_default();
        let minute = now.format("%Y-%m-%dT%H:%M").to_string();
        if seen.minute != minute {
            (seen.minute, seen.count) = (minute, 0);
        }
        seen.count += 1;
        if seen.count > STRANGER_PER_MINUTE {
            return Ok(());
        }
        count_ignored(&self.app).await?;
        if seen.replied.is_none_or(|last| now - last >= Span::hours(24)) {
            seen.replied = Some(now);
            let mut db = self.app.pool.acquire().await?;
            notices::queue(&mut db, None, sender.chat, "stranger", &Message::new(STRANGER_REPLY, "", "")).await?;
        }
        Ok(())
    }

    // ---- 定期的工作 ----------------------------------------------------------------------------

    async fn housekeeping(&mut self) -> Result<(), Error> {
        for sql in [
            "DELETE FROM messaging_outbox WHERE created_at < now() - interval '30 days'",
            "DELETE FROM messaging_linkcode WHERE expires_at < now() - interval '1 day'",
        ] {
            sqlx::query(sql).execute(&self.app.pool).await?;
        }
        chat::forget_old(&self.app).await?;
        comments::purge(&self.app.pool).await?;
        self.strangers.retain(|_, seen| seen.replied.is_some_and(|last| Utc::now() - last < Span::hours(24)));
        Ok(())
    }

    /// 每項各自一個交易，一項有問題不影響其他的。
    async fn check(&self) {
        for name in ["disk", "backup_worker", "backup_overdue", "comments"] {
            let done = async {
                let mut db = self.app.pool.begin().await?;
                match name {
                    "comments" => notices::flush_comments(&mut db).await?,
                    _ => check_one(&mut db, name).await?,
                }
                db.commit().await
            };
            if let Err(error) = done.await {
                eprintln!("定期檢查 {name} 失敗：{error}");
            }
        }
    }
}

const MAINTENANCE: &str = "/app/admin/maintenance/";

async fn check_one(db: &mut PgConnection, name: &str) -> sqlx::Result<()> {
    let (free, seen): (Option<i64>, Option<DateTime<Utc>>) =
        sqlx::query_as("SELECT disk_free_bytes, worker_seen_at FROM backups_backupstate WHERE id = 1")
            .fetch_optional(&mut *db)
            .await?
            .unwrap_or_default();
    let (event, bad, title, body, again, better) = match name {
        "disk" => {
            let Some(free) = free else { return Ok(()) };
            let (least, left) = (2 * LEAST_FREE as i64, backups::human(free));
            let body = format!("剩 {left}，低於 {}。空間不夠時無法上傳與備份。", backups::human(least));
            ("disk_low", free < least, "硬碟剩餘空間不足", body, "硬碟空間", format!("剩 {left}。"))
        }
        "backup_worker" => {
            let Some(seen) = seen else { return Ok(()) };
            let body = "超過兩分鐘沒有回報，備份與還原目前無法執行。請在主機上執行 sudo ./start.sh。".into();
            let is_silent = Utc::now() - seen > Span::minutes(2);
            ("backup_worker_down", is_silent, "backup 服務停止回應", body, "backup 服務", "又開始回報了。".into())
        }
        _ => {
            let body = "自動備份已經超過兩個週期沒有成功。".into();
            ("backup_overdue", backups::overdue(db).await?, "太久沒有成功備份", body, "自動備份", "又正常了。".into())
        }
    };
    if bad {
        notices::raise(db, name, event, Message::new(title, body, MAINTENANCE)).await
    } else {
        notices::resolve(db, name, event, Message::new(again, better, MAINTENANCE)).await
    }
}

/// 沒有綁定的人傳了幾則，按小時計，只留最近一天。
async fn count_ignored(app: &App) -> sqlx::Result<()> {
    let now = Utc::now();
    let mut db = app.pool.begin().await?;
    let mut counts: Json<Map<String, Value>> =
        sqlx::query_scalar("SELECT ignored FROM messaging_messengerstate WHERE id = 1 FOR UPDATE").fetch_one(&mut *db).await?;
    let oldest = hour_key(now - Span::hours(24));
    counts.retain(|hour, _| *hour > oldest);
    let count = counts.get(&hour_key(now)).and_then(Value::as_i64).unwrap_or(0) + 1;
    counts.insert(hour_key(now), json!(count));
    sqlx::query("UPDATE messaging_messengerstate SET ignored = $1 WHERE id = 1").bind(&counts).execute(&mut *db).await?;
    db.commit().await
}

/// 用一次性的代碼綁定。代碼不對、過期、用過，或帳號不能綁定時都是 false，對方看不出差別。
async fn redeem(app: &App, code: &str, sender: &Sender) -> Result<bool, Error> {
    let mut db = app.pool.begin().await?;
    let owner: Option<(i64, Uuid)> = sqlx::query_as(
        "SELECT c.id, c.user_id FROM messaging_linkcode c JOIN users_user u ON u.id = c.user_id
         WHERE c.code_hash = $1 AND c.used_at IS NULL AND c.expires_at > now() AND u.is_active AND u.role = 'admin' FOR UPDATE OF c",
    )
    .bind(messaging::code_hash(code))
    .fetch_optional(&mut *db)
    .await?;
    let Some((entry, owner)) = owner else { return Ok(false) };
    sqlx::query("UPDATE messaging_linkcode SET used_at = now(), used_by_telegram_id = $2 WHERE id = $1")
        .bind(entry)
        .bind(sender.id)
        .execute(&mut *db)
        .await?;
    let user = User::lock(&mut db, owner).await?.ok_or(Error::Broken("綁定的帳號不存在"))?;
    let label = sender.label();
    // 一個網站帳號只能綁一個 Telegram，反過來也是。
    let before: Option<(i64, i64)> =
        sqlx::query_as("SELECT telegram_user_id, chat_id FROM messaging_telegramlink WHERE user_id = $1 FOR UPDATE")
            .bind(owner)
            .fetch_optional(&mut *db)
            .await?;
    if let Some((telegram, chat)) = before {
        if telegram != sender.id {
            let body =
                format!("{} 的網站帳號綁定了新的 Telegram（{label}），這個帳號已解除綁定。不是你做的話，請立刻登入網站檢查。", user.name());
            notices::queue(&mut db, owner, chat, "relinked", &Message::new("已改綁到其他 Telegram", body, "")).await?;
        }
        messaging::remove_link(&mut db, owner).await?;
    }
    let taken: Option<Uuid> = sqlx::query_scalar("SELECT user_id FROM messaging_telegramlink WHERE telegram_user_id = $1 FOR UPDATE")
        .bind(sender.id)
        .fetch_optional(&mut *db)
        .await?;
    if let Some(other) = taken {
        audit(&mut db, "telegram_unlinked", other, Some(owner), json!({ "reason": "linked_elsewhere", "telegram": label })).await?;
        messaging::remove_link(&mut db, other).await?;
    }
    sqlx::query(
        "INSERT INTO messaging_telegramlink (user_id, telegram_user_id, chat_id, display_name, username, bot_username, linked_at,
            awaiting, uploads_count, uploads_to)
         VALUES ($1, $2, $3, left($4, 128), left($5, 64), coalesce((SELECT bot_username FROM messaging_telegramconfig WHERE id = 1), ''),
            clock_timestamp(), '', 0, 'album')",
    )
    .bind(owner)
    .bind(sender.id)
    .bind(sender.chat)
    .bind(&sender.name)
    .bind(&sender.username)
    .execute(&mut *db)
    .await?;
    audit(&mut db, "telegram_linked", owner, Some(owner), json!({ "telegram": label })).await?;
    let body =
        format!("這個 Telegram 帳號已綁定到 Knowledge Hub 的 {}（管理員）。要解除，在網站的「系統 › 通知」按「解除綁定」。", user.name());
    notices::queue(&mut db, owner, sender.chat, "linked", &Message::new("綁定完成", body, "")).await?;
    db.commit().await?;
    Ok(true)
}
