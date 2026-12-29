//! 文件的動態：每次有意義的改變一筆，和改變寫在同一筆交易裡。

use serde_json::{Map, Value, json};
use sqlx::{PgConnection, types::Json};
use uuid::Uuid;

/// `detail` 裡空的項目不會存。
pub async fn record(
    db: &mut PgConnection,
    document: Uuid,
    actor: Uuid,
    action: &str,
    version: Option<i32>,
    detail: Value,
) -> sqlx::Result<()> {
    let is_empty = |value: &Value| match value {
        Value::Null => true,
        Value::String(text) => text.is_empty(),
        Value::Array(list) => list.is_empty(),
        Value::Object(map) => map.is_empty(),
        _ => false,
    };
    let detail: Map<String, Value> = match detail {
        Value::Object(map) => map.into_iter().filter(|(_, value)| !is_empty(value)).collect(),
        _ => Map::new(),
    };
    sqlx::query(
        "INSERT INTO documents_documentactivity (document_id, actor_id, action, version_number, detail, created_at)
         VALUES ($1, $2, $3, $4, $5, clock_timestamp())",
    )
    .bind(document)
    .bind(actor)
    .bind(action)
    .bind(version)
    .bind(Value::Object(detail))
    .execute(db)
    .await?;
    Ok(())
}

/// 文件設定當時的樣子，用來找出改了什麼。
#[derive(sqlx::FromRow)]
pub struct Snapshot {
    pub title: String,
    pub format: String,
    pub category_id: Option<Uuid>,
    category_name: Option<String>,
    pub presentation: String,
    pub gallery_layout: String,
    pub cover_image_id: Option<Uuid>,
    pub cover_crop: Option<Json<Value>>,
    #[sqlx(skip)]
    pub tags: Vec<(Uuid, String)>,
}

impl Snapshot {
    pub async fn take(db: &mut PgConnection, document: Uuid) -> sqlx::Result<Snapshot> {
        let mut found: Snapshot = sqlx::query_as(
            "SELECT d.title, d.format, d.category_id, c.name AS category_name, d.presentation, d.gallery_layout, d.cover_image_id, d.cover_crop
             FROM documents_document d LEFT JOIN documents_category c ON c.id = d.category_id WHERE d.id = $1",
        )
        .bind(document)
        .fetch_one(&mut *db)
        .await?;
        found.tags = sqlx::query_as(
            "SELECT t.id, t.name FROM documents_document_tags dt JOIN documents_tag t ON t.id = dt.tag_id WHERE dt.document_id = $1",
        )
        .bind(document)
        .fetch_all(db)
        .await?;
        Ok(found)
    }

    pub fn crop(&self) -> Option<&Value> {
        self.cover_crop.as_ref().map(|crop| &crop.0)
    }

    /// 和現在比較，有改變就記一筆。
    pub async fn record_changes(self, db: &mut PgConnection, document: Uuid, actor: Uuid) -> sqlx::Result<()> {
        let now = Snapshot::take(db, document).await?;
        let mut changes = Map::new();
        let mut changed = |name: &str, from: Value, to: Value| drop(changes.insert(name.into(), json!({ "from": from, "to": to })));
        if self.title != now.title {
            changed("title", json!(self.title), json!(now.title));
        }
        if self.category_id != now.category_id {
            changed("category", json!(self.category_name), json!(now.category_name));
        }
        if self.presentation != now.presentation {
            changed("presentation", json!(self.presentation), json!(now.presentation));
        }
        if self.gallery_layout != now.gallery_layout {
            changed("gallery_layout", json!(self.gallery_layout), json!(now.gallery_layout));
        }
        // 只記封面有沒有設定，不記是哪一張。
        let is_set = |crop: Option<&Value>| crop.is_some_and(|crop| crop.as_object().is_some_and(|crop| !crop.is_empty()));
        if self.cover_image_id != now.cover_image_id {
            changed("cover", json!(self.cover_image_id.is_some()), json!(now.cover_image_id.is_some()));
        } else if self.crop() != now.crop() {
            changed("cover_crop", json!(is_set(self.crop())), json!(is_set(now.crop())));
        }
        let missing_from = |some: &[(Uuid, String)], others: &[(Uuid, String)]| {
            let mut names: Vec<String> =
                some.iter().filter(|(id, _)| !others.iter().any(|(other, _)| other == id)).map(|(_, name)| name.clone()).collect();
            names.sort();
            names
        };
        let (added, removed) = (missing_from(&now.tags, &self.tags), missing_from(&self.tags, &now.tags));
        if !added.is_empty() || !removed.is_empty() {
            changes.insert("tags".into(), json!({ "added": added, "removed": removed }));
        }
        if changes.is_empty() {
            return Ok(());
        }
        record(db, document, actor, "metadata", None, Value::Object(changes)).await
    }
}
