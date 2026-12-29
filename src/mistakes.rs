//! 錯題本：一張照片是一題。成員可以看，Editor 和 Admin 可以改，每位成員都能標示「學會了」。對應 mistakes/。
//! 上鎖的順序固定是先錯題本、再題目。

use axum::{
    Json,
    extract::{Request, State},
    http::{Method, StatusCode},
    response::IntoResponse,
};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, FromRow, PgConnection, PgPool, Postgres, QueryBuilder};
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

use crate::{
    App,
    collections::Collections,
    documents::{self, require_editor},
    files, images,
    input::{self, Fields, Input, Text},
    publication::like,
    text,
    users::{Role, User, audit},
    versions,
    visit::Visit,
    web::{self, Answer, Error, Id},
};

const MAX_ITEMS: usize = 500;
const MAX_NOTE: usize = 5000;
const PAGE_SIZE: i64 = 24;
const REASONS: [(&str, &str); 6] = [
    ("concept", "觀念不清"),
    ("calculation", "計算錯誤"),
    ("careless", "粗心"),
    ("misread", "看錯題目"),
    ("unknown", "不會寫"),
    ("other", "其他"),
];
const NOTEBOOK: &str = " d.presentation = 'mistakes' AND (EXISTS (SELECT 1 FROM mistakes_mistakesettings WHERE id = 1 AND enabled)) ";
const ACTIVE: &str = " m.deleted_at IS NULL ";
/// 移除後 24 小時內可以復原，之後照片和題目一起清掉。
const REMOVED: &str = " m.deleted_at > now() - interval '24 hours' ";

pub fn duplicate(text: impl Into<String>) -> Error {
    Error::Status(StatusCode::CONFLICT, text.into())
}

/// 照片已經在用了：由資料庫判斷，兩個人同時加入同一張也只會有一題。
fn or_duplicate(error: sqlx::Error) -> Error {
    match error.as_database_error() {
        Some(found) if found.is_unique_violation() => duplicate("這張照片已經在這份錯題本裡。"),
        _ => error.into(),
    }
}

pub async fn is_enabled(app: &App) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM mistakes_mistakesettings WHERE id = 1 AND enabled)").fetch_one(&app.pool).await
}

async fn require_enabled(app: &App) -> Result<(), Error> {
    if is_enabled(app).await? { Ok(()) } else { Err(Error::NoPage) }
}

// ---- 一題 ----------------------------------------------------------------------------------

#[derive(FromRow)]
struct Item {
    id: Uuid,
    document_id: Uuid,
    image_id: Uuid,
    width: i32,
    height: i32,
    number: Option<i64>,
    rotation: i16,
    stars: i16,
    learned: bool,
    reason: String,
    note: String,
    note_revision: i32,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    deleted_at: Option<DateTime<Utc>>,
    title: String,
    category_id: Option<Uuid>,
    category_name: Option<String>,
}

/// 後面接 WHERE。題號從 1 開始，不算已經移除的。
const ITEM: &str = "SELECT m.id, m.document_id, m.image_id, i.width, i.height, CASE WHEN m.deleted_at IS NULL THEN (
        SELECT count(*) FROM mistakes_mistakeitem o WHERE o.document_id = m.document_id AND o.deleted_at IS NULL
            AND (o.position, o.created_at, o.id) <= (m.position, m.created_at, m.id)) END AS number,
    m.rotation, m.stars, m.learned, m.reason, m.note, m.note_revision, m.created_at, m.updated_at, m.deleted_at,
    d.title, d.category_id, c.name AS category_name
    FROM mistakes_mistakeitem m JOIN documents_document d ON d.id = m.document_id JOIN documents_documentimage i ON i.id = m.image_id
    LEFT JOIN documents_category c ON c.id = d.category_id ";

impl Item {
    fn payload(&self) -> Value {
        json!({
            "id": self.id, "document": self.document_id, "number": self.number,
            "image": {
                "id": self.image_id, "url": format!("/api/images/{}/", self.image_id),
                "thumb": format!("/api/images/{}/thumb/", self.image_id), "width": self.width, "height": self.height,
            },
            "rotation": self.rotation, "stars": self.stars, "learned": self.learned, "reason": self.reason, "note": self.note,
            "note_revision": self.note_revision, "created_at": web::time(self.created_at), "updated_at": web::time(self.updated_at),
        })
    }

    async fn find(db: &mut PgConnection, id: Uuid) -> Result<Item, Error> {
        let sql = format!("{ITEM} WHERE m.id = $1 AND {ACTIVE} AND NOT d.is_trashed AND {NOTEBOOK}");
        sqlx::query_as(AssertSqlSafe(sql)).bind(id).fetch_optional(db).await?.ok_or(Error::Missing("MistakeItem"))
    }
}

async fn answer(app: &App, id: Uuid, status: StatusCode) -> Answer {
    let item = Item::find(&mut *app.pool.acquire().await?, id).await?;
    Ok((status, Json(item.payload())).into_response())
}

async fn lock_notebook(db: &mut PgConnection, id: Uuid) -> Result<(), Error> {
    documents::lock(db, NOTEBOOK, id).await
}

/// 題目在哪一份錯題本。`which` 是 ACTIVE 或 REMOVED。
async fn notebook_of(db: &mut PgConnection, item: Uuid, which: &str) -> Result<Uuid, Error> {
    let sql = format!(
        "SELECT m.document_id FROM mistakes_mistakeitem m JOIN documents_document d ON d.id = m.document_id
         WHERE m.id = $1 AND {which} AND NOT d.is_trashed AND {NOTEBOOK}"
    );
    sqlx::query_scalar(AssertSqlSafe(sql)).bind(item).fetch_optional(db).await?.ok_or(Error::Missing("MistakeItem"))
}

/// 鎖住錯題本，再鎖住題目。
async fn lock_item(db: &mut PgConnection, item: Uuid, which: &str) -> Result<Uuid, Error> {
    let document = notebook_of(db, item, which).await?;
    lock_notebook(db, document).await?;
    lock_only_item(db, item, which).await?;
    Ok(document)
}

async fn lock_only_item(db: &mut PgConnection, item: Uuid, which: &str) -> Result<(), Error> {
    let sql = format!("SELECT m.id FROM mistakes_mistakeitem m WHERE m.id = $1 AND {which} FOR UPDATE");
    let found: Option<Uuid> = sqlx::query_scalar(AssertSqlSafe(sql)).bind(item).fetch_optional(&mut *db).await?;
    found.ok_or(Error::Missing("MistakeItem"))?;
    notebook_of(db, item, which).await.map(drop)
}

async fn touch(db: &mut PgConnection, document: Uuid) -> sqlx::Result<()> {
    sqlx::query("UPDATE documents_document SET updated_at = clock_timestamp() WHERE id = $1").bind(document).execute(db).await?;
    Ok(())
}

async fn check_room(db: &mut PgConnection, document: Uuid) -> Result<(), Error> {
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM mistakes_mistakeitem WHERE document_id = $1 AND deleted_at IS NULL")
        .bind(document)
        .fetch_one(db)
        .await?;
    if count < MAX_ITEMS as i64 {
        return Ok(());
    }
    Err(Error::Invalid(json!({ "file": format!("一份錯題本最多 {MAX_ITEMS} 題，請另外建立一份。") })))
}

async fn check_photo(db: &mut PgConnection, image: Uuid, besides: Option<Uuid>) -> Result<(), Error> {
    let sql = format!("{ITEM} WHERE m.image_id = $1 AND {ACTIVE} AND ($2::uuid IS NULL OR m.id <> $2)");
    let twin: Option<Item> = sqlx::query_as(AssertSqlSafe(sql)).bind(image).bind(besides).fetch_optional(db).await?;
    match twin {
        Some(twin) => Err(duplicate(format!("這張照片已經是第 {} 題。", twin.number.unwrap_or(0)))),
        None => Ok(()),
    }
}

/// 星等、原因和筆記。
fn read_basics(fields: &mut Fields) -> (Option<i64>, Option<String>, Option<String>) {
    let stars = if fields.has("stars") { fields.number("stars", Some((0, 5)), false) } else { None };
    let reason = fields.choice("reason", &REASONS.map(|(value, _)| value), false, true);
    let note = fields.text("note", Text { most: MAX_NOTE, required: false, blank: true, trim: false });
    // 換一種輸入法打的字也要找得到，所以和搜尋用同一種寫法。
    (stars, reason, note.map(|note| note.nfc().collect()))
}

// ---- 錯題本 --------------------------------------------------------------------------------

pub async fn overview(State(app): State<App>) -> Answer {
    web::ok(json!({
        "enabled": is_enabled(&app).await?,
        "reasons": REASONS.map(|(value, label)| json!({ "value": value, "label": label })),
        "max_items": MAX_ITEMS, "max_note": MAX_NOTE,
    }))
}

pub async fn create(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    let user = visit.member()?;
    require_editor(&user)?;
    require_enabled(&app).await?;
    let changes = documents::read_new(&app, request).await?;
    let id = versions::create_markdown(&app, &user, changes, "mistakes").await?;
    documents::created(documents::payload(&app, &user, id).await?)
}

pub async fn show(State(app): State<App>, visit: Visit, Id(id): Id) -> Answer {
    let user = visit.member()?;
    documents::require(&app.pool, NOTEBOOK, id).await?;
    let sql = format!("{ITEM} WHERE m.document_id = $1 AND {ACTIVE} ORDER BY m.position, m.created_at, m.id");
    let items: Vec<Item> = sqlx::query_as(AssertSqlSafe(sql)).bind(id).fetch_all(&app.pool).await?;
    let mut body = json!({
        "document": documents::payload(&app, &user, id).await?, "items": items.iter().map(Item::payload).collect::<Vec<_>>(),
    });
    if user.role != Role::Viewer {
        let sql = format!("{ITEM} WHERE m.document_id = $1 AND {REMOVED} ORDER BY m.deleted_at DESC, m.id");
        let removed: Vec<Item> = sqlx::query_as(AssertSqlSafe(sql)).bind(id).fetch_all(&app.pool).await?;
        let with_until = |item: &Item| {
            let mut row = item.payload();
            row["until"] = json!(item.deleted_at.map(|at| web::time(at + Duration::hours(24))));
            row
        };
        body["removed"] = removed.iter().map(with_until).collect();
    }
    web::ok(body)
}

pub async fn add(State(app): State<App>, visit: Visit, Id(document): Id, request: Request) -> Answer {
    let user = visit.member()?;
    app.limits.images.check(&user.id.to_string()).map_err(Error::Throttled)?;
    require_editor(&user)?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.plain_fields();
    let (stars, reason, note) = read_basics(&mut fields);
    fields.done()?;
    let Some(photo) = input.file else { return Err(no_photo()) };
    let id = add_photo(&app, &user, document, photo, (stars, reason, note)).await?;
    images::collect_occasionally(&app).await;
    answer(&app, id, StatusCode::CREATED).await
}

/// 一張照片就是一題，放在最後面。
pub async fn add_photo(
    app: &App,
    user: &User,
    document: Uuid,
    photo: files::Upload,
    (stars, reason, note): (Option<i64>, Option<String>, Option<String>),
) -> Result<Uuid, Error> {
    documents::require(&app.pool, NOTEBOOK, document).await?;
    check_room(&mut *app.pool.acquire().await?, document).await?; // 讀照片之前先看有沒有位置
    // 照片先存好；後面沒有成功時，一天後由平常的清理收走。
    let (image, _) = images::add(app, user, document, photo).await?;
    let id = Uuid::new_v4();
    let mut db = app.pool.begin().await?;
    lock_notebook(&mut db, document).await?;
    check_room(&mut db, document).await?;
    check_photo(&mut db, image.id, None).await?;
    sqlx::query(
        "INSERT INTO mistakes_mistakeitem (id, document_id, image_id, position, stars, learned, reason, note, note_revision, rotation,
            created_by_id, created_at, updated_at)
         VALUES ($1, $2, $3, (SELECT coalesce(max(position) + 1, 0) FROM mistakes_mistakeitem WHERE document_id = $2), $4::bigint::smallint,
            false, $5, $6, 0, 0, $7, clock_timestamp(), clock_timestamp())",
    )
    .bind(id)
    .bind(document)
    .bind(image.id)
    .bind(stars.unwrap_or(0))
    .bind(reason.unwrap_or_default())
    .bind(note.unwrap_or_default())
    .bind(user.id)
    .execute(&mut *db)
    .await
    .map_err(or_duplicate)?;
    touch(&mut db, document).await?;
    db.commit().await?;
    Ok(id)
}

/// 這些題目現在是第幾題，由小到大。
pub async fn numbers(pool: &PgPool, document: Uuid, items: &[Uuid]) -> sqlx::Result<Vec<i64>> {
    sqlx::query_scalar(
        "SELECT number FROM (SELECT id, row_number() OVER (ORDER BY position, created_at, id) AS number
         FROM mistakes_mistakeitem WHERE document_id = $1 AND deleted_at IS NULL) AS n WHERE id = ANY($2) ORDER BY number",
    )
    .bind(document)
    .bind(items)
    .fetch_all(pool)
    .await
}

fn no_photo() -> Error {
    Error::Invalid(json!({ "file": "請選擇照片。" }))
}

/// `items` 是全部題目的新順序；同時有人加入或移除時不做任何改變。
pub async fn reorder(State(app): State<App>, visit: Visit, Id(document): Id, request: Request) -> Answer {
    require_editor(&*visit.member()?)?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let wanted = fields.ids("items", None, MAX_ITEMS);
    fields.done()?;
    let wanted = wanted.unwrap_or_default();
    let mut db = app.pool.begin().await?;
    lock_notebook(&mut db, document).await?;
    let mut now: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM mistakes_mistakeitem WHERE document_id = $1 AND deleted_at IS NULL ORDER BY id FOR UPDATE")
            .bind(document)
            .fetch_all(&mut *db)
            .await?;
    let mut sorted = wanted.clone();
    sorted.sort_unstable();
    now.sort_unstable();
    if sorted != now {
        return Err(duplicate("題目已經有變動，請重新整理後再調整順序。"));
    }
    let moved = sqlx::query(
        "UPDATE mistakes_mistakeitem m SET position = w.at - 1 FROM unnest($1::uuid[]) WITH ORDINALITY AS w(id, at)
         WHERE m.id = w.id AND m.position <> w.at - 1",
    )
    .bind(wanted)
    .execute(&mut *db)
    .await?;
    if moved.rows_affected() > 0 {
        touch(&mut db, document).await?;
    }
    db.commit().await?;
    Ok(web::empty(StatusCode::NO_CONTENT))
}

// ---- 題目 ----------------------------------------------------------------------------------

pub async fn item(State(app): State<App>, visit: Visit, Id(id): Id, request: Request) -> Answer {
    if visit.method == Method::GET {
        return answer(&app, id, StatusCode::OK).await;
    }
    require_editor(&*visit.member()?)?;
    if visit.method == Method::DELETE {
        let mut db = app.pool.begin().await?;
        let document = lock_item(&mut db, id, ACTIVE).await?;
        sqlx::query("UPDATE mistakes_mistakeitem SET deleted_at = clock_timestamp(), updated_at = clock_timestamp() WHERE id = $1")
            .bind(id)
            .execute(&mut *db)
            .await?;
        touch(&mut db, document).await?;
        db.commit().await?;
        return Ok(web::empty(StatusCode::NO_CONTENT));
    }
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let (stars, reason, note) = read_basics(&mut fields);
    let rotation = fields.choice("rotation", &["0", "90", "180", "270"], false, false).and_then(|turn| turn.parse::<i16>().ok());
    let revision = if fields.has("note_revision") { fields.number("note_revision", Some((0, i64::MAX)), false) } else { None };
    if fields.errors.is_empty() && note.is_some() && revision.is_none() {
        fields.fail("note_revision", &["請提供筆記的版本。"]);
    }
    fields.done()?;

    let mut db = app.pool.begin().await?;
    let document = lock_item(&mut db, id, ACTIVE).await?;
    let old = Item::find(&mut db, id).await?;
    let note = note.filter(|note| *note != old.note);
    if note.is_some() && revision != Some(old.note_revision.into()) {
        let body = json!({ "detail": "筆記已經被別人改過。請確認後再存。", "item": old.payload() });
        return Ok((StatusCode::CONFLICT, Json(body)).into_response());
    }
    let stars = stars.map(|stars| stars as i16).filter(|&stars| stars != old.stars);
    let reason = reason.filter(|reason| *reason != old.reason);
    let rotation = rotation.filter(|&rotation| rotation != old.rotation);
    if note.is_some() || stars.is_some() || reason.is_some() || rotation.is_some() {
        sqlx::query(
            "UPDATE mistakes_mistakeitem SET note_revision = note_revision + CASE WHEN $2::text IS NULL THEN 0 ELSE 1 END,
                note = coalesce($2, note), stars = coalesce($3, stars), reason = coalesce($4, reason), rotation = coalesce($5, rotation),
                updated_at = clock_timestamp() WHERE id = $1",
        )
        .bind(id)
        .bind(note)
        .bind(stars)
        .bind(reason)
        .bind(rotation)
        .execute(&mut *db)
        .await?;
        touch(&mut db, document).await?;
    }
    db.commit().await?;
    answer(&app, id, StatusCode::OK).await
}

/// 每位成員都可以標示；不算更新錯題本。
pub async fn learned(State(app): State<App>, Id(id): Id, request: Request) -> Answer {
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let learned = fields.flag("learned", true);
    fields.done()?;
    let mut db = app.pool.begin().await?;
    lock_only_item(&mut db, id, ACTIVE).await?;
    sqlx::query("UPDATE mistakes_mistakeitem SET learned = $2, updated_at = clock_timestamp() WHERE id = $1 AND learned <> $2")
        .bind(id)
        .bind(learned)
        .execute(&mut *db)
        .await?;
    db.commit().await?;
    answer(&app, id, StatusCode::OK).await
}

/// 同一題換一張照片；沒有其他地方使用時，舊的會由清理收走。
pub async fn photo(State(app): State<App>, visit: Visit, Id(id): Id, request: Request) -> Answer {
    let user = visit.member()?;
    app.limits.images.check(&user.id.to_string()).map_err(Error::Throttled)?;
    require_editor(&user)?;
    let photo = Input::read(&app, request).await?.file.ok_or_else(no_photo)?;
    let document = notebook_of(&mut *app.pool.acquire().await?, id, ACTIVE).await?;
    let (image, _) = images::add(&app, &user, document, photo).await?;
    let mut db = app.pool.begin().await?;
    lock_item(&mut db, id, ACTIVE).await?;
    if Item::find(&mut db, id).await?.image_id != image.id {
        check_photo(&mut db, image.id, Some(id)).await?;
        sqlx::query("UPDATE mistakes_mistakeitem SET image_id = $2, rotation = 0, updated_at = clock_timestamp() WHERE id = $1")
            .bind(id)
            .bind(image.id)
            .execute(&mut *db)
            .await
            .map_err(or_duplicate)?;
        touch(&mut db, document).await?;
    }
    db.commit().await?;
    answer(&app, id, StatusCode::OK).await
}

pub async fn restore(State(app): State<App>, visit: Visit, Id(id): Id) -> Answer {
    require_editor(&*visit.member()?)?;
    let mut db = app.pool.begin().await?;
    let document = lock_item(&mut db, id, REMOVED).await?;
    check_room(&mut db, document).await?;
    let image: Uuid = sqlx::query_scalar("SELECT image_id FROM mistakes_mistakeitem WHERE id = $1").bind(id).fetch_one(&mut *db).await?;
    check_photo(&mut db, image, None).await?;
    sqlx::query("UPDATE mistakes_mistakeitem SET deleted_at = NULL, updated_at = clock_timestamp() WHERE id = $1")
        .bind(id)
        .execute(&mut *db)
        .await
        .map_err(or_duplicate)?;
    touch(&mut db, document).await?;
    db.commit().await?;
    answer(&app, id, StatusCode::OK).await
}

/// 找錯題：從每一份錯題本裡找，最重要的在前。
pub async fn find(State(app): State<App>, visit: Visit) -> Answer {
    require_enabled(&app).await?;
    let query = visit.query();
    let given = Input::query(&query).without_blanks();
    let mut fields = given.plain_fields();
    let category = fields.text("category", Text { required: false, ..Text::required() });
    let stars = fields.number("stars", Some((0, 5)), true).unwrap_or(0);
    let unlearned = fields.flag("unlearned", false).unwrap_or(false);
    let reason = fields.choice("reason", &REASONS.map(|(value, _)| value), false, false);
    let words = fields.text("q", Text { most: 240, ..Text::optional() }).unwrap_or_default();
    let page = fields.number("page", Some((1, 1_000_000)), true).unwrap_or(1);
    fields.done()?;
    let categories = match category.as_deref() {
        None => None,
        Some("uncategorized") => Some(Vec::new()),
        Some(category) => {
            let id = input::alone(category, |fields, name| fields.id(name, true))?;
            Some(Collections::load(&app.pool).await?.subtree(id))
        }
    };
    let terms = text::terms_of(&words);
    let filter = |sql: &mut QueryBuilder<Postgres>| {
        sql.push(" WHERE ").push(ACTIVE).push(" AND NOT d.is_trashed AND ").push(NOTEBOOK).push(" AND m.stars >= ").push_bind(stars);
        match &categories {
            Some(ids) if ids.is_empty() => drop(sql.push(" AND d.category_id IS NULL")),
            Some(ids) => drop(sql.push(" AND d.category_id = ANY(").push_bind(ids.clone()).push(")")),
            None => {}
        }
        if unlearned {
            sql.push(" AND NOT m.learned");
        }
        if let Some(reason) = &reason {
            sql.push(" AND m.reason = ").push_bind(reason.clone());
        }
        for term in &terms {
            sql.push(" AND (upper(m.note) LIKE upper(").push_bind(like(term));
            sql.push(") OR upper(d.title) LIKE upper(").push_bind(like(term)).push("))");
        }
    };
    let mut sql = QueryBuilder::new("SELECT count(*) FROM mistakes_mistakeitem m JOIN documents_document d ON d.id = m.document_id");
    filter(&mut sql);
    let count: i64 = sql.build_query_scalar().fetch_one(&app.pool).await?;
    let mut sql = QueryBuilder::new(ITEM);
    filter(&mut sql);
    sql.push(" ORDER BY m.stars DESC, m.created_at DESC, m.id LIMIT ").push_bind(PAGE_SIZE);
    sql.push(" OFFSET ").push_bind((page - 1) * PAGE_SIZE);
    let items: Vec<Item> = sql.build_query_as().fetch_all(&app.pool).await?;
    let show = |item: &Item| {
        let mut row = item.payload();
        row["title"] = json!(item.title);
        row["category"] = json!(item.category_id);
        row["category_name"] = json!(item.category_name);
        row
    };
    web::ok(json!({ "count": count, "page": page, "page_size": PAGE_SIZE, "results": items.iter().map(show).collect::<Vec<_>>() }))
}

// ---- 開關 ----------------------------------------------------------------------------------

/// 一個功能的開關：關掉只是看不到，內容都還在。
pub struct Switch {
    pub table: &'static str,
    pub action: &'static str,
    pub name: &'static str,
}

const SWITCH: Switch = Switch { table: "mistakes_mistakesettings", action: "mistake_settings_updated", name: "mistakes" };

impl Switch {
    pub async fn handle(&self, app: &App, visit: &Visit, request: Request) -> Answer {
        let table = self.table;
        if visit.method == Method::PUT {
            let user = visit.member()?;
            let input = Input::read(app, request).await?;
            let mut fields = input.fields();
            let value = fields.flag("enabled", true);
            fields.done()?;
            let value = value.unwrap_or_default();
            let mut db = app.pool.begin().await?;
            let sql = format!("INSERT INTO {table} (id, enabled) VALUES (1, false) ON CONFLICT DO NOTHING");
            sqlx::query(AssertSqlSafe(sql)).execute(&mut *db).await?;
            let sql = format!(
                "UPDATE {table} SET enabled = $1, updated_at = clock_timestamp(), updated_by_id = $2 WHERE id = 1 AND enabled <> $1"
            );
            let changed = sqlx::query(AssertSqlSafe(sql)).bind(value).bind(user.id).execute(&mut *db).await?;
            if changed.rows_affected() > 0 {
                audit(&mut db, self.action, user.id, Some(user.id), json!({ self.name: { "from": !value, "to": value } })).await?;
            }
            db.commit().await?;
        }
        let sql = format!("SELECT enabled FROM {table} WHERE id = 1");
        let enabled: Option<bool> = sqlx::query_scalar(AssertSqlSafe(sql)).fetch_optional(&app.pool).await?;
        web::ok(json!({ "enabled": enabled.unwrap_or(false) }))
    }
}

pub async fn settings(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    SWITCH.handle(&app, &visit, request).await
}
