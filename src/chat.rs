//! 用 Telegram 傳照片到相簿或錯題本。對應 messaging/uploads.py 與 notebooks.py。
//! 相簿是以相簿方式呈現的 Markdown 文件；一批照片加在最後面，存成一個新版本。

use std::{collections::BTreeSet, sync::LazyLock};

use chrono::{DateTime, Duration, NaiveDate, Utc};
use regex::Regex;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, FromRow};
use uuid::Uuid;

use crate::{
    App,
    documents::{self, Changes, VISIBLE},
    files::Upload,
    gallery_block, images,
    messaging::{ALBUM, DAILY, MAX_MB, NEW_COLLECTION},
    mistakes,
    notices::{self, Message},
    publication::like,
    site::Site,
    telegram::{Client, Failure},
    users::User,
    versions,
    web::Error,
};

const RECENT: i64 = 6;
const FOUND: i64 = 8;
/// 同一批照片最後一張之後等幾秒，確定沒有下一張。
const QUIET: i64 = 3;
const NOTEBOOK: &str = " d.presentation = 'mistakes' AND NOT d.is_trashed ";
const OFF: &str = "錯題本目前沒有開放";
const OFF_BODY: &str = "管理員可以在「系統 › 網站設定」開啟。要把相片放進相簿，用 /album 選一本。";
const COMPRESSED: &str = "以「相片」方式傳送的已被 Telegram 壓縮；要原圖請用「檔案」方式傳送。";
const LAYOUTS: [(&str, &str); 6] =
    [("", "跟隨系統預設"), ("justified", "齊邊"), ("grid", "方格"), ("masonry", "瀑布流"), ("vertical", "直列"), ("carousel", "輪播")];

/// 綁定的 Telegram 帳號。
#[derive(FromRow)]
pub struct Link {
    pub id: i64,
    pub user_id: Uuid,
    pub chat_id: i64,
    pub awaiting: String,
    awaiting_until: Option<DateTime<Utc>>,
    current_album_id: Option<Uuid>,
    current_notebook_id: Option<Uuid>,
    uploads_to: String,
    uploads_day: Option<NaiveDate>,
    uploads_count: i32,
}

#[derive(FromRow, Clone, PartialEq)]
struct Book {
    id: Uuid,
    title: String,
}

/// 沒有做的原因；`Error` 以外的都用文字告訴傳的人。
type Done = Result<(), Error>;

fn first(text: &str, most: usize) -> String {
    text.chars().take(most).collect()
}

impl Link {
    const COLUMNS: &str = "SELECT l.id, l.user_id, l.chat_id, l.awaiting, l.awaiting_until, l.current_album_id, l.current_notebook_id,
        l.uploads_to, l.uploads_day, l.uploads_count FROM messaging_telegramlink l ";

    /// 綁定的帳號要還是使用中的管理員。
    pub async fn of(app: &App, telegram: i64) -> sqlx::Result<Option<Link>> {
        let sql = format!(
            "{} JOIN users_user u ON u.id = l.user_id WHERE l.telegram_user_id = $1 AND u.is_active AND u.role = 'admin'",
            Self::COLUMNS
        );
        sqlx::query_as(AssertSqlSafe(sql)).bind(telegram).fetch_optional(&app.pool).await
    }

    async fn by_id(app: &App, id: i64) -> sqlx::Result<Option<Link>> {
        let sql = format!("{} WHERE l.id = $1", Self::COLUMNS);
        sqlx::query_as(AssertSqlSafe(sql)).bind(id).fetch_optional(&app.pool).await
    }

    pub async fn user(&self, app: &App) -> Result<User, Error> {
        User::find(&app.pool, self.user_id).await?.ok_or(Error::Broken("綁定的帳號不存在"))
    }

    pub async fn say(&self, app: &App, message: &Message) -> Done {
        Ok(notices::queue(&mut *app.pool.acquire().await?, self.user_id, self.chat_id, "reply", message).await?)
    }

    pub async fn tell(&self, app: &App, title: impl Into<String>, body: impl Into<String>) -> Done {
        self.say(app, &Message::new(title, body, "")).await
    }

    async fn offer(&self, app: &App, title: impl Into<String>, body: impl Into<String>, markup: Option<Value>) -> Done {
        let mut message = Message::new(title, body, "");
        message.markup = markup;
        self.say(app, &message).await
    }

    fn to_notebook(&self) -> bool {
        self.uploads_to == "mistakes"
    }

    /// 現在放進哪一本相簿：用 /album 選的，否則是網站的預設。
    async fn album(&self, app: &App) -> sqlx::Result<Option<Book>> {
        if let Some(album) = book(app, ALBUM, self.current_album_id).await? {
            return Ok(Some(album));
        }
        let default: Option<Option<Uuid>> =
            sqlx::query_scalar("SELECT default_album_id FROM messaging_telegramconfig WHERE id = 1").fetch_optional(&app.pool).await?;
        book(app, ALBUM, default.flatten()).await
    }

    /// 選的錯題本已經不在時是 None，不會改放進相簿。
    async fn notebook(&self, app: &App) -> sqlx::Result<Option<Book>> {
        if self.to_notebook() { book(app, NOTEBOOK, self.current_notebook_id).await } else { Ok(None) }
    }

    async fn use_album(&self, app: &App, album: Uuid) -> sqlx::Result<()> {
        sqlx::query("UPDATE messaging_telegramlink SET current_album_id = $2, uploads_to = 'album' WHERE id = $1")
            .bind(self.id)
            .bind(album)
            .execute(&app.pool)
            .await
            .map(drop)
    }

    // ---- 等對方回答 ----

    pub async fn wait_for(&self, app: &App, what: &str) -> Done {
        sqlx::query("UPDATE messaging_telegramlink SET awaiting = $2, awaiting_until = now() + interval '5 minutes' WHERE id = $1")
            .bind(self.id)
            .bind(what)
            .execute(&app.pool)
            .await?;
        let question = match what {
            "album_name" => "新相簿的名稱？",
            "album_search" => "要搜尋的相簿名稱？",
            _ => "要搜尋的錯題本名稱？",
        };
        self.offer(app, question, "直接回覆這則訊息，5 分鐘內有效。", Some(json!({ "force_reply": true }))).await
    }

    pub async fn cancel_wait(&self, app: &App) -> sqlx::Result<()> {
        sqlx::query("UPDATE messaging_telegramlink SET awaiting = '', awaiting_until = NULL WHERE id = $1 AND awaiting <> ''")
            .bind(self.id)
            .execute(&app.pool)
            .await
            .map(drop)
    }

    /// bot 問過的問題的答案；沒有問過就是 false。
    pub async fn answered(&self, app: &App, text: &str) -> Result<bool, Error> {
        self.cancel_wait(app).await?;
        if self.awaiting.is_empty() || self.awaiting_until.is_none_or(|until| until <= Utc::now()) {
            return Ok(false);
        }
        match self.awaiting.as_str() {
            "album_search" => self.show_albums(app, &first(text, 60)).await?,
            "mistake_search" => self.show_notebooks(app, &first(text, 60)).await?,
            _ => self.create_album(app, text).await?,
        }
        Ok(true)
    }

    // ---- 選相簿 ----

    pub async fn show_albums(&self, app: &App, query: &str) -> Done {
        let current = if self.to_notebook() { None } else { self.album(app).await? };
        let keyboard = |found: &[Book]| {
            let mut rows = buttons(found, current.as_ref(), "album");
            rows.push(json!([{ "text": "搜尋…", "callback_data": "album:search" }, { "text": "新相簿…", "callback_data": "album:new" }]));
            Some(json!({ "inline_keyboard": rows }))
        };
        if !query.is_empty() {
            let found = books(app, ALBUM, query, FOUND).await?;
            if found.is_empty() {
                return self.offer(app, format!("找不到「{query}」"), "換個關鍵字再試，或按「新相簿…」建立。", keyboard(&[])).await;
            }
            return self.offer(app, format!("「{query}」找到 {} 本", found.len()), "點一下就切換。", keyboard(&found)).await;
        }
        let found = with_current(books(app, ALBUM, "", RECENT).await?, current.as_ref());
        let title = match &current {
            Some(album) => format!("目前：〈{}〉", album.title),
            None if self.to_notebook() => "目前放進錯題本".into(),
            None => "還沒有選相簿".into(),
        };
        let body = if found.is_empty() { "還沒有任何相簿。按「新相簿…」建立一本。" } else { "要換到哪一本？" };
        self.offer(app, title, body, keyboard(&found)).await
    }

    pub async fn choose_album(&self, app: &App, id: &str) -> Done {
        let Some(album) = book(app, ALBUM, Uuid::parse_str(id).ok()).await? else {
            return self.tell(app, "這本相簿已經不存在", "用 /album 重新選擇。").await;
        };
        self.use_album(app, album.id).await?;
        let body = format!("之後的相片會放進〈{}〉。", album.title);
        self.say(app, &Message::new("已切換", body, page(album.id)).link("開啟相簿")).await
    }

    async fn create_album(&self, app: &App, text: &str) -> Done {
        let title = first(&crate::comments::one_line(text), 120);
        if title.is_empty() {
            return self.tell(app, "沒有收到名稱", "用 /album 再按一次「新相簿…」。").await;
        }
        let (album, place) = match self.make_album(app, &title).await {
            Ok(made) => made,
            Err(error) => return self.tell(app, "無法建立相簿", reason(error, true).await?).await,
        };
        self.use_album(app, album).await?;
        let site = Site::current(&app.pool).await?;
        let default = LAYOUTS[1..].iter().find(|layout| layout.0 == site.gallery_layout).map_or("齊邊", |layout| layout.1);
        let buttons: Vec<Value> = LAYOUTS[1..]
            .iter()
            .map(|(value, label)| json!({ "text": label, "callback_data": format!("layout:{album}:{value}") }))
            .collect();
        let follow = json!({ "text": format!("跟隨系統預設（目前：{default}）"), "callback_data": format!("layout:{album}:default") });
        let body = format!("〈{title}〉在「{place}」，之後的相片會放進這本。\n要用哪種版面？不選就跟隨系統預設。");
        let mut message = Message::new("已建立相簿", body, page(album)).link("開啟相簿");
        message.markup = Some(json!({ "inline_keyboard": [[follow], buttons[..3], buttons[3..]] }));
        self.say(app, &message).await
    }

    /// 相簿的編號和放在哪個集合。
    async fn make_album(&self, app: &App, title: &str) -> Result<(Uuid, String), Error> {
        let (user, site) = (self.user(app).await?, Site::current(&app.pool).await?);
        let mut db = app.pool.begin().await?;
        let chosen: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT c.id, c.name FROM documents_category c LEFT JOIN messaging_telegramconfig t ON t.new_album_category_id = c.id
             WHERE t.id = 1 OR (c.name = $1 AND c.parent_id IS NULL) ORDER BY t.id NULLS LAST LIMIT 1",
        )
        .bind(NEW_COLLECTION)
        .fetch_optional(&mut *db)
        .await?;
        let (category, place) = match chosen {
            Some(chosen) => chosen,
            None => {
                let sql =
                    "INSERT INTO documents_category (id, name, description, color, position) VALUES ($1, $2, '', '', 0) RETURNING id, name";
                sqlx::query_as(sql).bind(Uuid::new_v4()).bind(NEW_COLLECTION).fetch_one(&mut *db).await?
            }
        };
        let new = Changes { title: Some(title.into()), category: Some(Some(category)), ..Changes::default() };
        let album = versions::create_markdown_in(app, &mut db, &user, new, "article").await?;
        let gallery = Changes { presentation: Some("gallery".into()), ..Changes::default() };
        documents::change(&mut db, app, &site, user.id, VISIBLE, album, gallery).await?;
        db.commit().await?;
        Ok((album, place))
    }

    /// 新相簿的版面；內文已經有相簿區塊時一起改。
    pub async fn set_layout(&self, app: &App, id: &str, key: &str) -> Done {
        let value = if key == "default" { "" } else { key };
        let label = LAYOUTS.iter().find(|layout| layout.0 == value).map(|layout| layout.1);
        let (Some(album), Some(label)) = (book(app, ALBUM, Uuid::parse_str(id).ok()).await?, label) else {
            return self.tell(app, "這本相簿已經不存在", "用 /album 重新選擇。").await;
        };
        let change = async {
            let (user, site) = (self.user(app).await?, Site::current(&app.pool).await?);
            let mut db = app.pool.begin().await?;
            let layout = Changes { gallery_layout: Some(value.into()), ..Changes::default() };
            documents::change(&mut db, app, &site, user.id, VISIBLE, album.id, layout).await?;
            versions::rewrite(app, &mut db, &user, album.id, "Telegram：相簿版面", |text| gallery_block::relabel(text, value)).await?;
            Ok(db.commit().await?)
        };
        if let Err(error) = change.await {
            return self.tell(app, "無法設定版面", reason(error, true).await?).await;
        }
        self.tell(app, "已設定版面", format!("〈{}〉：{label}。之後可以在網站的文件資訊裡修改。", album.title)).await
    }

    // ---- 選錯題本 ----

    pub async fn show_notebooks(&self, app: &App, query: &str) -> Done {
        if !mistakes::is_enabled(app).await? {
            return self.tell(app, OFF, OFF_BODY).await;
        }
        let current = self.notebook(app).await?;
        if !query.is_empty() {
            let found = books(app, NOTEBOOK, query, FOUND).await?;
            if found.is_empty() {
                return self.tell(app, format!("找不到「{query}」"), "換個關鍵字再試，或用 /mistake 看最近的錯題本。").await;
            }
            let markup = json!({ "inline_keyboard": buttons(&found, current.as_ref(), "mistake") });
            return self.offer(app, format!("「{query}」找到 {} 本", found.len()), "點一下就切換。", Some(markup)).await;
        }
        let mut found = books(app, NOTEBOOK, "", RECENT + 1).await?;
        if found.is_empty() {
            let body = "先在網站的集合頁按「新增錯題本」，再回來用 /mistake 選。";
            return self.say(app, &Message::new("還沒有錯題本", body, "/app/").link("開啟網站")).await;
        }
        let more = found.len() as i64 > RECENT;
        found.truncate(RECENT as usize);
        let mut rows = buttons(&with_current(found, current.as_ref()), current.as_ref(), "mistake");
        if more {
            rows.push(json!([{ "text": "搜尋…", "callback_data": "mistake:search" }]));
        }
        let title = current.map_or("要放進哪一本錯題本？".into(), |book| format!("目前：錯題本〈{}〉", book.title));
        let body = "點一下就切換。之後傳的相片，一張就是一題。";
        self.offer(app, title, body, Some(json!({ "inline_keyboard": rows }))).await
    }

    pub async fn choose_notebook(&self, app: &App, id: &str) -> Done {
        if !mistakes::is_enabled(app).await? {
            return self.tell(app, OFF, OFF_BODY).await;
        }
        let Some(notebook) = book(app, NOTEBOOK, Uuid::parse_str(id).ok()).await? else {
            return self.tell(app, "這本錯題本已經不存在", "用 /mistake 重新選擇。").await;
        };
        sqlx::query("UPDATE messaging_telegramlink SET uploads_to = 'mistakes', current_notebook_id = $2 WHERE id = $1")
            .bind(self.id)
            .bind(notebook.id)
            .execute(&app.pool)
            .await?;
        let body = format!(
            "之後的相片會放進〈{}〉，一張就是一題，說明文字會存成筆記。\n題目的字比較小時，請用「檔案」方式傳送。\n要改回相簿，用 /album。",
            notebook.title
        );
        self.say(app, &Message::new("已切換到錯題本", body, page(notebook.id)).link("開啟錯題本")).await
    }

    // ---- 收照片 ----

    /// 先記下來，等同一批都到了再由 `flush` 加入。不會加入的馬上回覆原因。
    pub async fn receive(&self, app: &App, message: &Value) -> Done {
        let on: Option<bool> =
            sqlx::query_scalar("SELECT uploads_enabled FROM messaging_telegramconfig WHERE id = 1").fetch_optional(&app.pool).await?;
        if on == Some(false) {
            return self.tell(app, "目前沒有開放上傳", "管理員可以在「系統 › 通知」開啟。").await;
        }
        let Some((file, size, as_file)) = photo_of(message) else {
            return self.tell(app, "沒有上傳", "目前只支援相片。影片和其他檔案請從網站上傳。").await;
        };
        if size.is_some_and(|size| size > MAX_MB * 1024 * 1024) {
            return self.tell(app, "沒有上傳", "檔案超過 20 MB（Telegram 的限制）。請從網站上傳。").await;
        }
        let file = file.ok_or(Error::Broken("相片沒有檔案編號"))?;
        let today = Utc::now().with_timezone(&app.config.time_zone).date_naive();
        let count = if self.uploads_day == Some(today) { self.uploads_count } else { 0 };
        if count >= DAILY {
            return self.tell(app, "今天的上傳已達上限", format!("每天最多 {DAILY} 張，明天再傳，或從網站上傳。")).await;
        }
        sqlx::query("UPDATE messaging_telegramlink SET uploads_day = $2, uploads_count = $3 WHERE id = $1")
            .bind(self.id)
            .bind(today)
            .bind(count + 1)
            .execute(&app.pool)
            .await?;
        let number = message["message_id"].as_i64();
        let group = match &message["media_group_id"] {
            Value::String(group) if !group.is_empty() => group.clone(),
            _ => format!("single:{}", number.unwrap_or(0)),
        };
        sqlx::query(
            "INSERT INTO messaging_pendingphoto (link_id, \"group\", file_id, file_size, as_file, caption, message_id, received_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, clock_timestamp())",
        )
        .bind(self.id)
        .bind(first(&group, 64))
        .bind(file)
        .bind(size)
        .bind(as_file)
        .bind(first(message["caption"].as_str().unwrap_or(""), 1024))
        .bind(number.unwrap_or(0))
        .execute(&app.pool)
        .await?;
        Ok(())
    }

    /// 改放到別的地方之前，已經傳來的先放進原本要放的地方。
    pub async fn settle(&self, app: &App, client: &Client) -> Done {
        flush(app, client, Some(self.id)).await
    }

    async fn add_to_album(&self, app: &App, client: &Client, photos: &[Photo]) -> Done {
        let Some(album) = self.album(app).await? else {
            return self.tell(app, "還沒有選相簿", format!("{} 張沒有上傳。先用 /album 選一本相簿，再傳一次。", photos.len())).await;
        };
        let user = self.user(app).await?;
        let (mut added, mut failed, mut compressed) = (Vec::new(), BTreeSet::new(), false);
        for photo in photos {
            let stored = async { images::add(app, &user, album.id, photo.fetch(app, client).await?).await };
            match stored.await {
                Ok((stored, _)) => {
                    added.push(format!("![{}](/api/images/{}/)", alt(&photo.caption), stored.id));
                    compressed |= !photo.as_file;
                }
                Err(error) => drop(failed.insert(reason(error, false).await?)),
            }
        }
        let count = added.len();
        if count > 0 {
            let save = async {
                let mut db = app.pool.begin().await?;
                let layout: String = sqlx::query_scalar("SELECT gallery_layout FROM documents_document WHERE id = $1")
                    .bind(album.id)
                    .fetch_one(&mut *db)
                    .await?;
                let add = |text: &str| Some(gallery_block::add_pictures(text, &added, &layout));
                versions::rewrite(app, &mut db, &user, album.id, &format!("Telegram 上傳 {count} 張"), add).await?;
                Ok(db.commit().await?)
            };
            if let Err(error) = save.await {
                return self.tell(app, "沒有加入相簿", format!("存版本失敗：{}", reason(error, false).await?)).await;
            }
        }
        let first = format!("已加入 {count} 張到〈{}〉。", album.title);
        let url = if count > 0 { page(album.id) } else { String::new() };
        self.report(app, "已加入相簿", (count, photos.len()), first, failed, compressed, Message::new("", "", url).link("開啟相簿")).await
    }

    /// 每張照片各是一題，順序和傳送時相同。
    async fn add_to_notebook(&self, app: &App, client: &Client, photos: &[Photo]) -> Done {
        if !mistakes::is_enabled(app).await? {
            return self.tell(app, OFF, format!("{} 張沒有上傳。{OFF_BODY}", photos.len())).await;
        }
        let Some(notebook) = self.notebook(app).await? else {
            let body = format!("{} 張沒有上傳。用 /mistake 選另一本，或用 /album 選相簿，再傳一次。", photos.len());
            return self.tell(app, "選好的錯題本已經不存在", body).await;
        };
        let user = self.user(app).await?;
        let (mut added, mut failed, mut compressed) = (Vec::new(), BTreeSet::new(), false);
        for photo in photos {
            let made = async {
                let file = photo.fetch(app, client).await?;
                mistakes::add_photo(app, &user, notebook.id, file, (None, None, Some(photo.caption.clone()))).await
            };
            match made.await {
                Ok(id) => {
                    added.push(id);
                    compressed |= !photo.as_file;
                }
                Err(error) => drop(failed.insert(reason(error, false).await?)),
            }
        }
        let numbers = mistakes::numbers(&app.pool, notebook.id, &added).await?;
        let first = format!("已加入〈{}〉{}。重要性和為什麼錯，可以到網站上填。", notebook.title, ranges(&numbers));
        let (url, link) = match added.as_slice() {
            [] => (String::new(), "開啟錯題本"),
            [only] => (format!("{}questions/{only}/", page(notebook.id)), "開啟這題"),
            _ => (page(notebook.id), "開啟錯題本"),
        };
        let count = (added.len(), photos.len());
        self.report(app, "已加入錯題本", count, first, failed, compressed, Message::new("", "", url).link(link)).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn report(
        &self,
        app: &App,
        title: &str,
        (added, all): (usize, usize),
        first: String,
        failed: BTreeSet<String>,
        compressed: bool,
        mut message: Message,
    ) -> Done {
        let mut lines = Vec::new();
        if added > 0 {
            lines.push(first);
        }
        if added < all {
            lines.push(format!("{} 張沒有上傳：{}", all - added, failed.into_iter().collect::<Vec<_>>().join("；")));
        }
        if compressed {
            lines.push(COMPRESSED.into());
        }
        message.title = match added {
            0 => "沒有上傳",
            _ if added < all => "部分沒有上傳",
            _ => title,
        }
        .into();
        message.body = lines.join("\n");
        self.say(app, &message).await
    }
}

fn page(document: Uuid) -> String {
    format!("/app/docs/{document}/")
}

async fn book(app: &App, which: &str, id: Option<Uuid>) -> sqlx::Result<Option<Book>> {
    let sql = format!("SELECT d.id, d.title FROM documents_document d WHERE {which} AND d.id = $1");
    sqlx::query_as(AssertSqlSafe(sql)).bind(id).fetch_optional(&app.pool).await
}

async fn books(app: &App, which: &str, query: &str, most: i64) -> sqlx::Result<Vec<Book>> {
    let sql = format!(
        "SELECT d.id, d.title FROM documents_document d WHERE {which} AND upper(d.title) LIKE upper($1) ORDER BY d.updated_at DESC LIMIT $2"
    );
    sqlx::query_as(AssertSqlSafe(sql)).bind(like(query)).bind(most).fetch_all(&app.pool).await
}

/// 最近的裡面沒有目前這本時，放在最前面。
fn with_current(mut found: Vec<Book>, current: Option<&Book>) -> Vec<Book> {
    if let Some(current) = current
        && !found.contains(current)
    {
        found.insert(0, current.clone());
    }
    found
}

fn buttons(found: &[Book], current: Option<&Book>, kind: &str) -> Vec<Value> {
    let button = |book: &Book| {
        let mark = if current.is_some_and(|current| current.id == book.id) { "（目前）" } else { "" };
        let title = if book.title.chars().count() <= 36 { book.title.clone() } else { format!("{}…", first(&book.title, 35)) };
        json!([{ "text": format!("{title}{mark}"), "callback_data": format!("{kind}:{}", book.id) }])
    };
    found.iter().map(button).collect()
}

/// [3, 4, 5, 8] 寫成「第 3–5、8 題」。
fn ranges(numbers: &[i64]) -> String {
    let mut parts: Vec<(i64, i64)> = Vec::new();
    for &number in numbers {
        match parts.last_mut() {
            Some(last) if last.1 == number - 1 => last.1 = number,
            _ => parts.push((number, number)),
        }
    }
    let parts: Vec<String> = parts.iter().map(|(a, b)| if a == b { a.to_string() } else { format!("{a}–{b}") }).collect();
    format!("第 {} 題", parts.join("、"))
}

/// 圖片的說明文字，去掉會破壞 Markdown 的括號。
fn alt(caption: &str) -> String {
    static BRACKETS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\[\]\r\n]+").expect("固定的規則"));
    first(&crate::comments::one_line(&BRACKETS.replace_all(caption, " ")), 200)
}

/// 給傳照片的人看的原因。`strict` 時，不是輸入造成的問題照樣當成錯誤。
async fn reason(error: Error, strict: bool) -> Result<String, Error> {
    if matches!(error, Error::Database(_) | Error::Broken(_)) {
        if strict {
            return Err(error);
        }
        eprintln!("無法加入照片：{error:?}");
        return Ok("無法處理".into());
    }
    let body = axum::response::IntoResponse::into_response(error).into_body();
    let body: Value =
        axum::body::to_bytes(body, 1 << 20).await.ok().and_then(|body| serde_json::from_slice(&body).ok()).unwrap_or_default();
    let value = body.as_object().and_then(|body| body.values().next()).unwrap_or(&body);
    let value = value.as_array().and_then(|list| list.first()).unwrap_or(value);
    Ok(value.as_str().filter(|text| !text.is_empty()).unwrap_or("無法處理").to_string())
}

// ---- 等著加入的照片 ---------------------------------------------------------------------------

/// 影片、貼圖這些也算，才能回覆說不支援。
pub fn is_media(message: &Value) -> bool {
    ["photo", "document", "video", "animation", "video_note", "audio", "voice", "sticker"].iter().any(|kind| {
        let value = &message[*kind];
        value.as_object().is_some_and(|value| !value.is_empty()) || value.as_array().is_some_and(|value| !value.is_empty())
    })
}

/// 檔案編號、大小，和是不是以「檔案」傳送的原圖。
fn photo_of(message: &Value) -> Option<(Option<String>, Option<i64>, bool)> {
    let read = |file: &Value, as_file| (file["file_id"].as_str().map(str::to_string), file["file_size"].as_i64(), as_file);
    let area = |size: &Value| {
        let number = |name: &str| size[name].as_i64().unwrap_or(0);
        (number("width") * number("height"), number("file_size"))
    };
    if let Some(sizes) = message["photo"].as_array().filter(|sizes| !sizes.is_empty()) {
        return sizes.iter().rev().max_by_key(|size| area(size)).map(|largest| read(largest, false));
    }
    let document = &message["document"];
    document["mime_type"].as_str().filter(|kind| kind.starts_with("image/")).map(|_| read(document, true))
}

#[derive(FromRow)]
struct Photo {
    id: i64,
    file_id: String,
    as_file: bool,
    caption: String,
}

impl Photo {
    async fn fetch(&self, app: &App, client: &Client) -> Result<Upload, Error> {
        let told = |failure: Failure| {
            let text = if failure.description.is_empty() { "下載失敗".into() } else { failure.description };
            Error::Invalid(json!({ "detail": text }))
        };
        let content = client.download(&self.file_id, MAX_MB as u64 * 1024 * 1024).await.map_err(told)?;
        Upload::of(app, "telegram-photo".into(), content).await
    }
}

/// 加入每一批已經到齊的照片。`only` 是只處理這個帳號，而且不再等下一張。
pub async fn flush(app: &App, client: &Client, only: Option<i64>) -> Done {
    let groups: Vec<(i64, String)> = sqlx::query_as(
        "SELECT link_id, \"group\" FROM messaging_pendingphoto WHERE $1::bigint IS NULL OR link_id = $1 GROUP BY 1, 2
         HAVING $1::bigint IS NOT NULL OR \"group\" LIKE 'single:%' OR max(received_at) <= clock_timestamp() - make_interval(secs => $2)
         ORDER BY min(id)",
    )
    .bind(only)
    .bind(QUIET as f64)
    .fetch_all(&app.pool)
    .await?;
    for (owner, group) in groups {
        let sql = "SELECT id, file_id, as_file, caption FROM messaging_pendingphoto WHERE link_id = $1 AND \"group\" = $2 ORDER BY message_id, id";
        let photos: Vec<Photo> = sqlx::query_as(sql).bind(owner).bind(&group).fetch_all(&app.pool).await?;
        let Some(link) = Link::by_id(app, owner).await?.filter(|_| !photos.is_empty()) else { continue };
        let done = if link.to_notebook() {
            link.add_to_notebook(app, client, &photos).await
        } else {
            link.add_to_album(app, client, &photos).await
        };
        sqlx::query("DELETE FROM messaging_pendingphoto WHERE id = ANY($1)")
            .bind(photos.iter().map(|photo| photo.id).collect::<Vec<_>>())
            .execute(&app.pool)
            .await?;
        done?;
    }
    Ok(())
}

/// 有沒有照片在等。
pub async fn is_waiting(app: &App) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM messaging_pendingphoto)").fetch_one(&app.pool).await
}

pub async fn forget_old(app: &App) -> sqlx::Result<()> {
    let before = Utc::now() - Duration::hours(1);
    sqlx::query("DELETE FROM messaging_pendingphoto WHERE received_at < $1").bind(before).execute(&app.pool).await.map(drop)
}
