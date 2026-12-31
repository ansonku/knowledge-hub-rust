//! 用自己的權杖連進來的工具：連結本的 AI 工具，和網頁剪藏的擴充功能。一個連線是一台電腦上的一個工具。
//! 對應 linkbooks/connections.py 和 clipper/connections.py。
//! 權杖只存雜湊值。同一次登入的權杖有相同的 grant id，連線記著目前有效的那一個，所以隨時可以停用。

use std::collections::{HashMap, HashSet};

use axum::extract::{Request, State};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Map, Value, json};
use sqlx::{AssertSqlSafe, FromRow, PgConnection};
use uuid::Uuid;

use crate::{
    App,
    input::{Input, Text},
    linkbook_api::require_enabled,
    linkbooks::{self, BOOK},
    mfa, oauth,
    users::{User, audit},
    visit::Visit,
    web::{self, Answer, Error, Id},
};

/// 哪一種連線。一種的權杖對另一種沒有用。
pub struct Kind {
    /// OAuth 用戶端和名稱。
    pub tools: &'static [(&'static str, &'static str)],
    pub scope: &'static str,
    table: &'static str,
    /// 操作紀錄裡的名稱。
    note: &'static str,
    /// 要選可以放進哪些連結本。
    pub has_books: bool,
}

pub static BOOKS: Kind = Kind {
    tools: &[("claude-code", "Claude Code")],
    scope: "connect",
    table: "linkbooks_linkconnection",
    note: "link_connection",
    has_books: true,
};
pub static CLIPS: Kind = Kind {
    tools: &[("chrome-clipper", "Chrome")],
    scope: "clip",
    table: "clipper_clipconnection",
    note: "clip_connection",
    has_books: false,
};

pub const MOST: i64 = 10;
pub const DAYS: [i64; 3] = [30, 90, 365];
pub const DEFAULT_DAYS: i64 = 90;

impl Kind {
    pub fn knows(&self, client: &str) -> bool {
        self.tools.iter().any(|(id, _)| *id == client)
    }

    pub fn tool_name<'a>(&self, client: &'a str) -> &'a str {
        self.tools.iter().find(|(id, _)| *id == client).map_or(client, |(_, name)| name)
    }

    /// 讀出連線 `k`。
    fn select(&self) -> String {
        let books = if self.has_books {
            "ARRAY(SELECT b.document_id FROM linkbooks_linkconnection_books b WHERE b.linkconnection_id = k.id ORDER BY b.id) AS books"
        } else {
            "NULL::uuid AS default_book_id, '{}'::uuid[] AS books"
        };
        format!(
            "SELECT k.*, {books}, k.grant_id <> '' AND EXISTS (SELECT 1 FROM allauth_idp_oidc_token t
                WHERE t.type = 'rt' AND t.data->>'grant_id' = k.grant_id) AS signed_in FROM {} k",
            self.table
        )
    }
}

#[derive(FromRow, Clone)]
pub struct Tool {
    pub id: Uuid,
    pub user_id: Uuid,
    pub client: String,
    pub name: String,
    pub default_book_id: Option<Uuid>,
    pub grant_id: String,
    pub expires_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    /// 勾選的書，包括在回收桶裡的。
    pub books: Vec<Uuid>,
    /// 還有可以換新權杖的登入。從備份還原的連線沒有。
    signed_in: bool,
}

impl Tool {
    pub async fn of(kind: &Kind, db: &mut PgConnection, user: Uuid) -> sqlx::Result<Vec<Tool>> {
        let sql = format!("{} WHERE k.user_id = $1 ORDER BY k.created_at, k.id", kind.select());
        sqlx::query_as(AssertSqlSafe(sql)).bind(user).fetch_all(db).await
    }

    /// 自己的連線並鎖住它，否則 404。先鎖連線再鎖書；不擋住同時把連結交給這個連線。
    pub async fn lock(kind: &Kind, db: &mut PgConnection, user: Uuid, id: Uuid) -> Result<Tool, Error> {
        let sql = format!("{} WHERE k.user_id = $1 AND k.id = $2 FOR NO KEY UPDATE OF k", kind.select());
        sqlx::query_as(AssertSqlSafe(sql)).bind(user).bind(id).fetch_optional(db).await?.ok_or(Error::NoPage)
    }

    /// 這次登入的連線；停用、到期、重新登入之後就沒有了。
    pub async fn live(kind: &Kind, db: &mut PgConnection, client: &str, user: Uuid, grant: &str) -> sqlx::Result<Option<Tool>> {
        if grant.is_empty() || !kind.knows(client) {
            return Ok(None);
        }
        let sql = format!(
            "{} JOIN users_user u ON u.id = k.user_id AND u.is_active
             WHERE k.grant_id = $1 AND k.user_id = $2 AND k.client = $3 AND k.expires_at > now()",
            kind.select()
        );
        sqlx::query_as(AssertSqlSafe(sql)).bind(grant).bind(user).bind(client).fetch_optional(db).await
    }

    pub fn state(&self) -> &'static str {
        match () {
            _ if self.expires_at <= Utc::now() => "expired",
            _ if self.signed_in => "active",
            _ => "signed_out",
        }
    }

    pub async fn note_use(&self, kind: &Kind, db: &mut PgConnection) -> sqlx::Result<()> {
        let sql = format!(
            "UPDATE {} SET last_used_at = now() WHERE id = $1 AND (last_used_at IS NULL OR last_used_at < now() - interval '1 minute')",
            kind.table
        );
        sqlx::query(AssertSqlSafe(sql)).bind(self.id).execute(db).await.map(drop)
    }

    /// 刪掉這次登入的所有權杖。
    pub async fn sign_out(&self, kind: &Kind, db: &mut PgConnection) -> sqlx::Result<()> {
        if !self.grant_id.is_empty() {
            sqlx::query("DELETE FROM allauth_idp_oidc_token WHERE data->>'grant_id' = $1").bind(&self.grant_id).execute(&mut *db).await?;
        }
        let sql = format!("UPDATE {} SET grant_id = '' WHERE id = $1", kind.table);
        sqlx::query(AssertSqlSafe(sql)).bind(self.id).execute(db).await.map(drop)
    }
}

fn bad(name: &str, problem: &str) -> Error {
    Error::Invalid(json!({ name: problem }))
}

/// 看得到的連結本，依書名排列。
pub async fn books(db: &mut PgConnection) -> sqlx::Result<Vec<(Uuid, String)>> {
    let sql = format!("SELECT d.id, d.title FROM documents_document d WHERE {BOOK} ORDER BY d.title, d.id");
    sqlx::query_as(AssertSqlSafe(sql)).fetch_all(db).await
}

async fn named(kind: &Kind, db: &mut PgConnection, user: Uuid, client: &str, name: &str, besides: Option<Uuid>) -> Result<String, Error> {
    let name = linkbooks::clean(name);
    if name.is_empty() {
        return Err(bad("name", "請輸入連線名稱。"));
    }
    let sql = format!(
        "SELECT EXISTS (SELECT 1 FROM {} WHERE user_id = $1 AND client = $2 AND upper(name) = upper($3) AND ($4::uuid IS NULL OR id <> $4))",
        kind.table
    );
    let is_taken: bool = sqlx::query_scalar(AssertSqlSafe(sql)).bind(user).bind(client).bind(&name).bind(besides).fetch_one(db).await?;
    if is_taken {
        Err(bad("name", "已經有同名的連線。要重新登入，請選原來那一個；要另外新增，請換一個名稱。"))
    } else {
        Ok(name)
    }
}

/// 檢查勾選的書，以及預設的是不是其中一本。
async fn check_books(db: &mut PgConnection, wanted: &HashSet<Uuid>, default: Option<Uuid>) -> Result<(), Error> {
    let open: HashSet<Uuid> = books(db).await?.into_iter().map(|(id, _)| id).filter(|id| wanted.contains(id)).collect();
    if open.is_empty() {
        return Err(bad("books", "請至少勾選一本連結本。"));
    }
    if open.len() < wanted.len() {
        return Err(bad("books", "有些連結本已經不在了，請重新整理後再選。"));
    }
    if default.is_some_and(|book| open.contains(&book)) {
        return Ok(());
    }
    Err(bad("default_book", "預設的連結本必須是勾選的其中一本。"))
}

pub async fn has_room(kind: &Kind, db: &mut PgConnection, user: Uuid) -> sqlx::Result<bool> {
    let sql = format!("SELECT count(*) < $2 FROM {} WHERE user_id = $1", kind.table);
    sqlx::query_scalar(AssertSqlSafe(sql)).bind(user).bind(MOST).fetch_one(db).await
}

/// 同意頁選的內容。
pub struct Wanted {
    /// 重新登入原來的連線；None 是新的。
    pub tool: Option<Uuid>,
    pub name: String,
    /// 網頁剪藏的連線沒有書。
    pub books: Vec<Uuid>,
    pub default_book: Option<Uuid>,
}

/// `allow` 會拒絕的情況，讓表單在輸入驗證碼之前先說。
pub async fn check_allowed(kind: &Kind, db: &mut PgConnection, user: Uuid, client: &str, wanted: &Wanted) -> Result<(), Error> {
    if kind.has_books {
        check_books(db, &wanted.books.iter().copied().collect(), wanted.default_book).await?;
    }
    if let Some(id) = wanted.tool {
        let sql = format!("SELECT EXISTS (SELECT 1 FROM {} WHERE user_id = $1 AND client = $2 AND id = $3)", kind.table);
        let is_there: bool = sqlx::query_scalar(AssertSqlSafe(sql)).bind(user).bind(client).bind(id).fetch_one(db).await?;
        return if is_there { Ok(()) } else { Err(bad("connection", "找不到這個連線，請重新選擇。")) };
    }
    if !has_room(kind, db, user).await? {
        return Err(bad("connection", &format!("已經有 {MOST} 個連線，不能再加新的。請先到個人設定刪除不用的連線。")));
    }
    named(kind, db, user, client, &wanted.name, None).await.map(drop)
}

/// 新的連線，或讓原來的重新登入；`grant` 是這次登入。
pub async fn allow(
    kind: &Kind,
    db: &mut PgConnection,
    user: Uuid,
    client: &str,
    wanted: &Wanted,
    days: i64,
    grant: &str,
) -> Result<(), Error> {
    // 兩個同時加入時不能多出第十一個。
    sqlx::query("SELECT id FROM users_user WHERE id = $1 FOR NO KEY UPDATE").bind(user).execute(&mut *db).await?;
    check_allowed(kind, db, user, client, wanted).await?;
    let until = Utc::now() + Duration::days(days);
    let (id, name) = match wanted.tool {
        Some(id) => {
            let tool = Tool::lock(kind, db, user, id).await?;
            tool.sign_out(kind, db).await?;
            let sql = format!("UPDATE {} SET expires_at = $2, grant_id = $3 WHERE id = $1", kind.table);
            sqlx::query(AssertSqlSafe(sql)).bind(id).bind(until).bind(grant).execute(&mut *db).await?;
            (id, tool.name)
        }
        None => {
            let (id, name) = (Uuid::new_v4(), linkbooks::clean(&wanted.name));
            let sql = format!(
                "INSERT INTO {} (id, user_id, client, name, grant_id, expires_at, created_at) VALUES ($1, $2, $3, $4, $5, $6, clock_timestamp())",
                kind.table
            );
            sqlx::query(AssertSqlSafe(sql)).bind(id).bind(user).bind(client).bind(&name).bind(grant).bind(until).execute(&mut *db).await?;
            (id, name)
        }
    };
    if kind.has_books {
        sqlx::query("UPDATE linkbooks_linkconnection SET default_book_id = $2 WHERE id = $1")
            .bind(id)
            .bind(wanted.default_book)
            .execute(&mut *db)
            .await?;
        set_books(db, id, &wanted.books).await?;
    }
    note(kind, db, if wanted.tool.is_some() { "signed_in" } else { "added" }, user, &name).await?;
    Ok(())
}

pub async fn note(kind: &Kind, db: &mut PgConnection, action: &str, user: Uuid, name: &str) -> sqlx::Result<()> {
    audit(db, &format!("{}_{action}", kind.note), user, Some(user), json!({ kind.note: name })).await
}

async fn set_books(db: &mut PgConnection, tool: Uuid, books: &[Uuid]) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM linkbooks_linkconnection_books WHERE linkconnection_id = $1 AND document_id <> ALL($2)")
        .bind(tool)
        .bind(books)
        .execute(&mut *db)
        .await?;
    sqlx::query(
        "INSERT INTO linkbooks_linkconnection_books (linkconnection_id, document_id) SELECT $1, unnest($2::uuid[]) ON CONFLICT DO NOTHING",
    )
    .bind(tool)
    .bind(books)
    .execute(db)
    .await?;
    Ok(())
}

/// 不再是使用中管理員的人沒有連線；之後恢復也要重新登入。
pub async fn stop_for_former_admin(db: &mut PgConnection, user: Uuid) -> sqlx::Result<()> {
    let is_admin: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users_user WHERE id = $1 AND is_active AND role = 'admin')")
        .bind(user)
        .fetch_one(&mut *db)
        .await?;
    if !is_admin {
        for kind in [&BOOKS, &CLIPS] {
            for tool in Tool::of(kind, db, user).await?.iter().filter(|tool| !tool.grant_id.is_empty()) {
                tool.sign_out(kind, db).await?;
            }
        }
    }
    Ok(())
}

// ---- API（只有自己的連線）---------------------------------------------------------------------

async fn payload(visit: &Visit) -> Answer {
    let user = visit.member()?;
    let mut db = visit.app.pool.acquire().await?;
    let open: HashMap<Uuid, String> = books(&mut db).await?.into_iter().collect();
    let counts: Vec<(Uuid, Uuid, i64)> = sqlx::query_as(
        "SELECT l.connection_id, l.document_id, count(*) FROM linkbooks_linkitem l JOIN linkbooks_linkconnection k ON k.id = l.connection_id
         WHERE k.user_id = $1 AND l.deleted_at IS NULL GROUP BY 1, 2 ORDER BY 2",
    )
    .bind(user.id)
    .fetch_all(&mut *db)
    .await?;
    let show = |tool: &Tool| {
        let mine = counts.iter().filter(|(owner, _, _)| *owner == tool.id);
        let links_in: Map<String, Value> = mine.clone().map(|(_, book, count)| (book.to_string(), json!(count))).collect();
        let books = tool.books.iter().filter_map(|id| Some(json!({ "id": id, "title": open.get(id)? })));
        json!({
            "id": tool.id, "name": tool.name, "tool": BOOKS.tool_name(&tool.client), "state": tool.state(), "books": books.collect::<Vec<_>>(),
            "default_book": tool.default_book_id.filter(|id| open.contains_key(id)),
            // 不能再用的書也算：它在那裡加的連結仍然是它的。
            "links": mine.map(|(_, _, count)| count).sum::<i64>(), "links_in": links_in,
            "last_used_at": tool.last_used_at.map(web::time), "expires_at": web::time(tool.expires_at), "created_at": web::time(tool.created_at),
        })
    };
    let tools = Tool::of(&BOOKS, &mut db, user.id).await?;
    let (url, login) = (oauth::endpoint_url(&visit.app, &visit.headers), "claude mcp login knowledge-hub");
    let connect = format!(
        "claude mcp add --transport http --scope user --client-id claude-code --callback-port 47123 knowledge-hub {url} && {login}"
    );
    web::ok(json!({
        "max": MOST, "commands": { "connect": connect, "login": login }, "connections": tools.iter().map(show).collect::<Vec<_>>(),
    }))
}

pub async fn list(State(app): State<App>, visit: Visit) -> Answer {
    require_enabled(&app).await?;
    payload(&visit).await
}

pub async fn update(State(app): State<App>, visit: Visit, Id(id): Id, request: Request) -> Answer {
    require_enabled(&app).await?;
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let name = fields.text("name", Text { most: 40, required: false, ..Text::required() });
    let books = if fields.has("books") { fields.ids("books", None, 500) } else { None };
    let default_book = fields.id("default_book", false);
    let code = fields.text("code", Text { most: 20, ..Text::optional() }).unwrap_or_default();
    let password = fields.text("password", Text { most: 512, trim: false, ..Text::optional() }).unwrap_or_default();
    fields.done()?;
    let mut db = app.pool.begin().await?;
    let tool = Tool::lock(&BOOKS, &mut db, user.id, id).await?;
    let name = match name {
        Some(name) => named(&BOOKS, &mut db, user.id, &tool.client, &name, Some(id)).await?,
        None => tool.name.clone(),
    };
    if books.is_some() || default_book.is_some() {
        // 在回收桶裡的書不會出現在頁面上，所以保持原樣。
        let open: HashSet<Uuid> = self::books(&mut db).await?.into_iter().map(|(id, _)| id).collect();
        let (shown, hidden): (HashSet<Uuid>, HashSet<Uuid>) = tool.books.iter().partition(|id| open.contains(id));
        let ticked: HashSet<Uuid> = books.map_or(shown, |books| books.into_iter().collect());
        let default = default_book.or(tool.default_book_id);
        check_books(&mut db, &ticked, default).await?;
        if ticked.iter().any(|id| !tool.books.contains(id)) {
            confirm(&visit, &user, &code, &password).await?;
        }
        set_books(&mut db, id, &ticked.union(&hidden).copied().collect::<Vec<_>>()).await?;
        sqlx::query("UPDATE linkbooks_linkconnection SET default_book_id = $2 WHERE id = $1")
            .bind(id)
            .bind(default)
            .execute(&mut *db)
            .await?;
    }
    sqlx::query("UPDATE linkbooks_linkconnection SET name = $2 WHERE id = $1").bind(id).bind(&name).execute(&mut *db).await?;
    note(&BOOKS, &mut db, "changed", user.id, &name).await?;
    db.commit().await?;
    payload(&visit).await
}

/// 重要的操作之前，再確認一次是本人。
pub async fn confirm(visit: &Visit, user: &User, code: &str, password: &str) -> Result<(), Error> {
    mfa::confirm(visit, user, code, password).await?.map_err(|refused| match refused {
        mfa::Refused::TooMany => Error::Status(axum::http::StatusCode::TOO_MANY_REQUESTS, refused.text().into()),
        mfa::Refused::Wrong(text) => web::reply(axum::http::StatusCode::FORBIDDEN, json!({ "detail": text, "identity": "True" })).into(),
    })
}

pub async fn stop(State(app): State<App>, visit: Visit, Id(id): Id) -> Answer {
    end(&app, &visit, id, "stopped").await
}

pub async fn remove(State(app): State<App>, visit: Visit, Id(id): Id) -> Answer {
    end(&app, &visit, id, "removed").await
}

async fn end(app: &App, visit: &Visit, id: Uuid, action: &str) -> Answer {
    require_enabled(app).await?;
    let user = visit.member()?;
    let mut db = app.pool.begin().await?;
    let tool = Tool::lock(&BOOKS, &mut db, user.id, id).await?;
    tool.sign_out(&BOOKS, &mut db).await?;
    note(&BOOKS, &mut db, action, user.id, &tool.name).await?;
    if action == "removed" {
        // 它加的連結留著，不再屬於任何連線。
        for sql in [
            "UPDATE linkbooks_linkitem SET connection_id = NULL WHERE connection_id = $1",
            "DELETE FROM linkbooks_linkconnection_books WHERE linkconnection_id = $1",
            "DELETE FROM linkbooks_linkconnection WHERE id = $1",
        ] {
            sqlx::query(sql).bind(id).execute(&mut *db).await?;
        }
    }
    db.commit().await?;
    payload(visit).await
}
