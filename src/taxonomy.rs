//! 集合和標籤的管理。

use axum::{
    extract::{FromRequestParts, Path, Request, State},
    http::{StatusCode, request::Parts},
};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, FromRow, PgConnection, PgPool};
use uuid::Uuid;

use crate::{
    App,
    activity::Snapshot,
    documents,
    input::{Input, Table, Text, python_id},
    visit::Visit,
    web::{self, Answer, Error},
};

const COLORS: [&str; 8] = ["blue", "teal", "green", "amber", "orange", "red", "purple", "gray"];
const MERGE_LIMIT: usize = 50;

/// 網址裡的 id；寫錯時是「找不到」，不是「沒有這個網址」。
pub struct Key(Uuid);

impl<S: Send + Sync> FromRequestParts<S> for Key {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Error> {
        let Ok(Path(raw)) = Path::<String>::from_request_parts(parts, state).await else { return Err(Error::NoPage) };
        if raw.contains('.') {
            return Err(web::no_such_page().into());
        }
        python_id(&raw).map(Key).ok_or(Error::NoPage)
    }
}

fn refuse<T>(name: &str, problem: &str) -> Result<T, Error> {
    Err(Error::Invalid(json!({ name: problem })))
}

/// 名稱重複，或上層同時被刪掉。
fn taken(error: sqlx::Error, name: &str, problem: &str) -> Error {
    match &error {
        sqlx::Error::Database(found) if found.is_unique_violation() || found.is_foreign_key_violation() => {
            Error::Invalid(json!({ name: problem }))
        }
        _ => error.into(),
    }
}

const TAKEN: &str = "名稱已被使用，或相關資料已變更。";

// ---- 集合 ----------------------------------------------------------------------------------

#[derive(FromRow)]
struct Category {
    id: Uuid,
    name: String,
    parent_id: Option<Uuid>,
    description: String,
    color: String,
    document_count: i64,
}

impl Category {
    fn payload(&self) -> Value {
        json!({
            "id": self.id, "name": self.name, "parent": self.parent_id, "description": self.description, "color": self.color,
            "document_count": self.document_count,
        })
    }
}

async fn categories(app: &App, visit: &Visit) -> Result<Vec<Category>, Error> {
    let visible = documents::visible_to(&app.pool, &*visit.member()?).await?;
    let sql = format!(
        "SELECT c.id, c.name, c.parent_id, c.description, c.color,
            (SELECT count(*) FROM documents_document d WHERE d.category_id = c.id AND NOT d.is_trashed AND {visible}) AS document_count
         FROM documents_category c ORDER BY c.position, c.name, c.id"
    );
    Ok(sqlx::query_as(AssertSqlSafe(sql)).fetch_all(&app.pool).await?)
}

pub async fn category_list(State(app): State<App>, visit: Visit) -> Answer {
    web::ok(categories(&app, &visit).await?.iter().map(Category::payload).collect())
}

pub async fn category(State(app): State<App>, visit: Visit, Key(id): Key) -> Answer {
    let found = categories(&app, &visit).await?.into_iter().find(|row| row.id == id);
    web::ok(found.ok_or(Error::Missing("Category"))?.payload())
}

/// 填的內容；沒有提到的是 None。
struct CategoryForm {
    name: Option<String>,
    parent: Option<Option<Uuid>>,
    description: Option<String>,
    color: Option<String>,
}

async fn read_category(app: &App, request: Request, is_new: bool) -> Result<CategoryForm, Error> {
    let input = Input::read(app, request).await?;
    let mut fields = input.fields();
    let form = CategoryForm {
        name: fields.text("name", Text { most: 120, required: is_new, ..Text::required() }),
        parent: fields.related(&app.pool, "parent", Table::Category, false).await?,
        description: fields.text("description", Text { most: 1000, ..Text::optional() }),
        color: fields.choice("color", &COLORS, false, true),
    };
    fields.done()?;
    Ok(form)
}

/// 一次只有一個人改集合的結構。
async fn lock_categories(db: &mut PgConnection) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('knowledge-hub:categories'))").execute(db).await.map(drop)
}

async fn next_position(db: &mut PgConnection, parent: Option<Uuid>) -> sqlx::Result<i32> {
    sqlx::query_scalar("SELECT coalesce(max(position) + 1, 0) FROM documents_category WHERE parent_id IS NOT DISTINCT FROM $1")
        .bind(parent)
        .fetch_one(db)
        .await
}

pub async fn create_category(State(app): State<App>, request: Request) -> Answer {
    let form = read_category(&app, request, true).await?;
    let mut db = app.pool.begin().await?;
    lock_categories(&mut db).await?;
    let color = match form.color.filter(|color| !color.is_empty()) {
        Some(color) => color,
        // 最少人用的顏色；灰色要自己選。
        None => {
            sqlx::query_scalar(
                "SELECT t.color FROM unnest($1::text[]) WITH ORDINALITY AS t(color, at)
                 ORDER BY (SELECT count(*) FROM documents_category c WHERE c.color = t.color), t.at LIMIT 1",
            )
            .bind(&COLORS[..7])
            .fetch_one(&mut *db)
            .await?
        }
    };
    let parent = form.parent.flatten();
    let category = Category {
        id: Uuid::new_v4(),
        name: form.name.unwrap_or_default(),
        parent_id: parent,
        description: form.description.unwrap_or_default(),
        color,
        document_count: 0,
    };
    let position = next_position(&mut db, parent).await?;
    sqlx::query("INSERT INTO documents_category (id, name, parent_id, description, color, position) VALUES ($1, $2, $3, $4, $5, $6)")
        .bind(category.id)
        .bind(&category.name)
        .bind(parent)
        .bind(&category.description)
        .bind(&category.color)
        .bind(position)
        .execute(&mut *db)
        .await
        .map_err(|error| taken(error, "name", TAKEN))?;
    db.commit().await.map_err(|error| taken(error, "name", TAKEN))?;
    documents::created(category.payload())
}

/// 不能把集合放進自己裡面。
async fn check_parent(db: &mut PgConnection, id: Uuid, parent: Option<Uuid>) -> Result<(), Error> {
    let inside: bool = sqlx::query_scalar(
        "WITH RECURSIVE below AS (SELECT $1::uuid AS id UNION SELECT c.id FROM documents_category c JOIN below b ON c.parent_id = b.id)
         SELECT EXISTS (SELECT 1 FROM below WHERE id = $2)",
    )
    .bind(id)
    .bind(parent)
    .fetch_one(db)
    .await?;
    if inside { refuse("parent", "不能將集合移到自己或自己的子集合底下。") } else { Ok(()) }
}

async fn exists(pool: &PgPool, table: Table, id: Uuid) -> Result<(), Error> {
    let (sql, name) = match table {
        Table::Category => ("SELECT id FROM documents_category WHERE id = $1", "Category"),
        Table::Tag => ("SELECT id FROM documents_tag WHERE id = $1", "Tag"),
    };
    sqlx::query_scalar::<_, Uuid>(sql).bind(id).fetch_optional(pool).await?.map(drop).ok_or(Error::Missing(name))
}

pub async fn update_category(State(app): State<App>, Key(id): Key, request: Request) -> Answer {
    exists(&app.pool, Table::Category, id).await?;
    let form = read_category(&app, request, false).await?;
    let mut db = app.pool.begin().await?;
    lock_categories(&mut db).await?;
    let now: Option<Option<Uuid>> =
        sqlx::query_scalar("SELECT parent_id FROM documents_category WHERE id = $1").bind(id).fetch_optional(&mut *db).await?;
    let before = now.ok_or(Error::Missing("Category"))?;
    let parent = form.parent.unwrap_or(before);
    check_parent(&mut db, id, parent).await?;
    // 換到別的地方時排在最後。
    let position = if parent == before { None } else { Some(next_position(&mut db, parent).await?) };
    let saved: Category = sqlx::query_as(
        "UPDATE documents_category SET name = coalesce($2, name), parent_id = $3, description = coalesce($4, description),
            color = coalesce($5, color), position = coalesce($6, position) WHERE id = $1
         RETURNING id, name, parent_id, description, color, 0::bigint AS document_count",
    )
    .bind(id)
    .bind(form.name)
    .bind(parent)
    .bind(form.description)
    .bind(form.color)
    .bind(position)
    .fetch_one(&mut *db)
    .await
    .map_err(|error| taken(error, "name", TAKEN))?;
    db.commit().await.map_err(|error| taken(error, "name", TAKEN))?;
    web::ok(saved.payload())
}

pub async fn delete_category(State(app): State<App>, Key(id): Key) -> Answer {
    exists(&app.pool, Table::Category, id).await?;
    let problem = "尚有文件或子分類使用此分類。";
    let mut db = app.pool.begin().await?;
    let used: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM documents_document WHERE category_id = $1) OR EXISTS (SELECT 1 FROM documents_category WHERE parent_id = $1)",
    )
    .bind(id)
    .fetch_one(&mut *db)
    .await?;
    if used {
        return refuse("detail", problem);
    }
    sqlx::query("UPDATE messaging_telegramconfig SET new_album_category_id = NULL WHERE new_album_category_id = $1")
        .bind(id)
        .execute(&mut *db)
        .await?;
    sqlx::query("DELETE FROM documents_category WHERE id = $1").bind(id).execute(&mut *db).await?;
    db.commit().await.map_err(|error| taken(error, "detail", problem))?;
    Ok(web::empty(StatusCode::NO_CONTENT))
}

/// 移到 `parent` 底下、`before` 的前面（沒有時排最後）。回傳所有集合的新順序。
pub async fn move_category(State(app): State<App>, visit: Visit, Key(id): Key, request: Request) -> Answer {
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let parent = fields.related(&app.pool, "parent", Table::Category, true).await?;
    let before = fields.id_or_null("before", true);
    fields.done()?;
    let (parent, before) = (parent.flatten(), before.flatten());
    exists(&app.pool, Table::Category, id).await?;
    let place: Option<String> =
        sqlx::query_scalar("SELECT name FROM documents_category WHERE id = $1").bind(parent).fetch_optional(&app.pool).await?;
    let place = place.map_or("最上層".to_string(), |name| format!("「{name}」裡"));
    let problem = format!("{place}已經有同名的集合，或集合已經變更。");

    let mut db = app.pool.begin().await?;
    lock_categories(&mut db).await?;
    check_parent(&mut db, id, parent).await?;
    let mut order: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM documents_category WHERE parent_id IS NOT DISTINCT FROM $1 AND id <> $2 ORDER BY position, name, id",
    )
    .bind(parent)
    .bind(id)
    .fetch_all(&mut *db)
    .await?;
    let at = match before {
        None => order.len(),
        Some(before) => match order.iter().position(|other| *other == before) {
            Some(at) => at,
            None => return refuse("before", "集合的順序已經被改過，請重新整理後再試一次。"),
        },
    };
    order.insert(at, id);
    sqlx::query("UPDATE documents_category SET parent_id = $2 WHERE id = $1")
        .bind(id)
        .bind(parent)
        .execute(&mut *db)
        .await
        .map_err(|error| taken(error, "parent", &problem))?;
    sqlx::query(
        "UPDATE documents_category c SET position = t.at - 1 FROM unnest($1::uuid[]) WITH ORDINALITY AS t(id, at) WHERE c.id = t.id",
    )
    .bind(&order)
    .execute(&mut *db)
    .await?;
    db.commit().await.map_err(|error| taken(error, "parent", &problem))?;
    web::ok(categories(&app, &visit).await?.iter().map(Category::payload).collect())
}

// ---- 標籤 ----------------------------------------------------------------------------------

type Tag = (Uuid, String, i64);

fn tag_payload((id, name, count): &Tag) -> Value {
    json!({ "id": id, "name": name, "document_count": count })
}

async fn tags(app: &App, visit: &Visit) -> Result<Vec<Tag>, Error> {
    let visible = documents::visible_to(&app.pool, &*visit.member()?).await?;
    let sql = format!(
        "SELECT t.id, t.name, (SELECT count(*) FROM documents_document_tags dt JOIN documents_document d ON d.id = dt.document_id
            WHERE dt.tag_id = t.id AND NOT d.is_trashed AND {visible}) FROM documents_tag t ORDER BY t.name, t.id"
    );
    Ok(sqlx::query_as(AssertSqlSafe(sql)).fetch_all(&app.pool).await?)
}

pub async fn tag_list(State(app): State<App>, visit: Visit) -> Answer {
    web::ok(tags(&app, &visit).await?.iter().map(tag_payload).collect())
}

pub async fn tag(State(app): State<App>, visit: Visit, Key(id): Key) -> Answer {
    let found = tags(&app, &visit).await?.into_iter().find(|tag| tag.0 == id);
    web::ok(tag_payload(&found.ok_or(Error::Missing("Tag"))?))
}

async fn read_tag(app: &App, request: Request, is_new: bool) -> Result<Option<String>, Error> {
    let input = Input::read(app, request).await?;
    let mut fields = input.fields();
    let name = fields.text("name", Text { most: 60, required: is_new, ..Text::required() });
    fields.done()?;
    Ok(name)
}

pub async fn create_tag(State(app): State<App>, request: Request) -> Answer {
    let name = read_tag(&app, request, true).await?.unwrap_or_default();
    let id = Uuid::new_v4();
    let saved = sqlx::query("INSERT INTO documents_tag (id, name) VALUES ($1, $2)").bind(id).bind(&name).execute(&app.pool).await;
    saved.map_err(|error| taken(error, "name", TAKEN))?;
    documents::created(tag_payload(&(id, name, 0)))
}

pub async fn update_tag(State(app): State<App>, visit: Visit, Key(id): Key, request: Request) -> Answer {
    exists(&app.pool, Table::Tag, id).await?;
    let name = read_tag(&app, request, false).await?;
    let saved =
        sqlx::query("UPDATE documents_tag SET name = coalesce($2, name) WHERE id = $1").bind(id).bind(name).execute(&app.pool).await;
    saved.map_err(|error| taken(error, "name", TAKEN))?;
    let found = tags(&app, &visit).await?.into_iter().find(|tag| tag.0 == id);
    web::ok(tag_payload(&found.ok_or(Error::Missing("Tag"))?))
}

pub async fn delete_tag(State(app): State<App>, Key(id): Key) -> Answer {
    exists(&app.pool, Table::Tag, id).await?;
    let mut db = app.pool.begin().await?;
    sqlx::query("DELETE FROM documents_document_tags WHERE tag_id = $1").bind(id).execute(&mut *db).await?;
    sqlx::query("DELETE FROM documents_tag WHERE id = $1").bind(id).execute(&mut *db).await?;
    db.commit().await?;
    Ok(web::empty(StatusCode::NO_CONTENT))
}

/// 把幾個標籤併成一個（只限管理員）。文件的更新時間不變，因為整理標籤不算編輯文件。
pub async fn merge_tags(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let sources = fields.ids("sources", Some("此列表不可為空。"), MERGE_LIMIT);
    let target = fields.id("target", true);
    fields.done()?;
    let (mut sources, target) = (sources.unwrap_or_default(), target.unwrap_or_default());
    let mut seen = std::collections::HashSet::new();
    sources.retain(|id| seen.insert(*id));
    if sources.contains(&target) {
        return refuse("target", "目標標籤不能同時是被合併的標籤。");
    }
    let mut db = app.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('knowledge-hub:tags'))").execute(&mut *db).await?;
    let mut all = sources.clone();
    all.push(target);
    let found: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM documents_tag WHERE id = ANY($1) ORDER BY id FOR UPDATE").bind(&all).fetch_all(&mut *db).await?;
    if found.len() != all.len() {
        return refuse("detail", "部分標籤已不存在，請重新整理後再試。");
    }
    let affected: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM documents_document WHERE id IN (SELECT document_id FROM documents_document_tags WHERE tag_id = ANY($1))
         ORDER BY id FOR UPDATE",
    )
    .bind(&sources)
    .fetch_all(&mut *db)
    .await?;
    for document in &affected {
        let before = Snapshot::take(&mut db, *document).await?;
        let mut tags: Vec<Uuid> = before.tags.iter().map(|(id, _)| *id).filter(|id| !sources.contains(id) && *id != target).collect();
        tags.push(target);
        documents::set_tags(&mut db, *document, &tags).await?;
        before.record_changes(&mut db, *document, user.id).await?;
    }
    sqlx::query("DELETE FROM documents_tag WHERE id = ANY($1)").bind(&sources).execute(&mut *db).await?;
    db.commit().await?;
    web::ok(json!({ "target": target, "merged": sources.len(), "documents": affected.len() }))
}
