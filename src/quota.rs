//! 上傳前確認空間：網站設定的上限，以及磁碟至少要留多少。

use axum::{
    Json,
    extract::{Request, State},
    http::{Method, StatusCode},
    response::IntoResponse,
};
use serde_json::{Map, Value, json};
use sqlx::PgPool;

use crate::{
    App,
    input::{Fields, Input},
    site::Site,
    users::audit,
    visit::Visit,
    web::{self, Answer, Error},
};

const GB: f64 = 1024.0 * 1024.0 * 1024.0;
pub const LEAST_FREE: u64 = 2 * 1024 * 1024 * 1024;

fn label(size: i64) -> String {
    let size = size as f64;
    if size >= GB / 10.0 { format!("{:.1} GB", size / GB) } else { format!("{} MB", (size / 1024.0 / 1024.0).round_ties_even().max(1.0)) }
}

fn full(text: String) -> Error {
    (StatusCode::PAYLOAD_TOO_LARGE, Json(json!({ "file": text }))).into_response().into()
}

pub async fn check_space(app: &App, site: &Site, incoming: i64) -> Result<(), Error> {
    if let Ok(disk) = rustix::fs::statvfs(&app.config.documents)
        && (disk.f_bavail * disk.f_frsize).saturating_sub(incoming as u64) < LEAST_FREE
    {
        eprintln!("拒絕上傳：磁碟剩餘空間會低於 2 GB");
        return Err(full("伺服器磁碟空間不足，暫時無法上傳。請通知管理員清理空間。".into()));
    }
    let Some(limit) = site.storage_limit.filter(|&limit| limit != 0) else { return Ok(()) };
    let used = used(&app.pool).await?;
    if used + incoming > limit {
        return Err(full(format!("儲存空間已達上限（已用 {}／上限 {}），請聯絡管理員。", label(used), label(limit))));
    }
    Ok(())
}

/// 算在上限裡的：資料庫、所有版本（包括舊的和回收桶裡的）、圖片和影片。
pub async fn used(pool: &PgPool) -> sqlx::Result<i64> {
    sqlx::query_scalar(
        "SELECT (pg_database_size(current_database()) + coalesce((SELECT sum(size) FROM documents_version), 0)
            + coalesce((SELECT sum(size) FROM documents_documentimage), 0)
            + coalesce((SELECT sum(size) FROM documents_documentvideo), 0))::bigint",
    )
    .fetch_one(pool)
    .await
}

// ---- 管理員的儲存空間頁面 ---------------------------------------------------------------------

/// 種類、名稱、最小、最大和預設的上限（MB）。
const KINDS: [(&str, &str, i64, i64, i64); 5] = [
    ("markdown", "Markdown 文件", 1, 50, 50),
    ("html", "HTML 文件", 1, 100, 50),
    ("pdf", "PDF 文件", 1, 100, 50),
    ("image", "圖片", 1, 30, 10),
    ("video", "影片", 10, 1024, 200),
];
const LEAST_LIMIT: i64 = 1 << 30;
const MOST_LIMIT: i64 = 1 << 50;

pub fn disk(app: &App) -> Option<Value> {
    let disk = rustix::fs::statvfs(&app.config.documents).ok()?;
    Some(json!({ "total_bytes": disk.f_blocks * disk.f_frsize, "free_bytes": disk.f_bavail * disk.f_frsize }))
}

/// 快滿了沒有：八成、九成和全滿。
pub fn level(used: i64, limit: Option<i64>) -> Option<&'static str> {
    let share = used as f64 / limit.filter(|&limit| limit != 0)? as f64;
    [(1.0, "full"), (0.9, "warning"), (0.8, "notice")].into_iter().find(|(least, _)| share >= *least).map(|(_, name)| name)
}

/// 圖片或影片依用途分開：目前版本使用、只有舊版本使用、沒有使用，以及回收桶裡的。
async fn media(pool: &PgPool, table: &str, through: &str, field: &str, also_used: &str) -> sqlx::Result<[i64; 4]> {
    let sql = format!(
        "SELECT coalesce(sum(size) FILTER (WHERE live AND current), 0)::bigint, coalesce(sum(size) FILTER (WHERE live AND used AND NOT current), 0)::bigint,
            coalesce(sum(size) FILTER (WHERE live AND NOT used AND NOT current), 0)::bigint, coalesce(sum(size) FILTER (WHERE NOT live), 0)::bigint
         FROM (SELECT m.size, NOT d.is_trashed AS live, EXISTS (SELECT 1 FROM {through} u WHERE u.{field} = m.id) AS used,
                {also_used} EXISTS (SELECT 1 FROM {through} u JOIN documents_version v ON v.id = u.version_id
                    JOIN documents_document o ON o.id = v.document_id WHERE u.{field} = m.id AND o.current_version_id = v.id) AS current
            FROM {table} m JOIN documents_document d ON d.id = m.document_id) AS found"
    );
    let (current, old, unused, trash): (i64, i64, i64, i64) = sqlx::query_as(sqlx::AssertSqlSafe(sql)).fetch_one(pool).await?;
    Ok([current, old, unused, trash])
}

async fn report(app: &App) -> Answer {
    let pool = &app.pool;
    let mut site = Site::current(pool).await?;
    let (database, current, old, trashed): (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT pg_database_size(current_database()), coalesce(sum(v.size) FILTER (WHERE NOT d.is_trashed AND d.current_version_id = v.id), 0)::bigint,
            coalesce(sum(v.size) FILTER (WHERE NOT d.is_trashed AND d.current_version_id IS DISTINCT FROM v.id), 0)::bigint,
            coalesce(sum(v.size) FILTER (WHERE d.is_trashed), 0)::bigint
         FROM documents_version v JOIN documents_document d ON d.id = v.document_id",
    )
    .fetch_one(pool)
    .await?;
    // 錯題用的照片沒有版本，也算使用中。
    let questions = "EXISTS (SELECT 1 FROM mistakes_mistakeitem q WHERE q.image_id = m.id) OR";
    let images = media(pool, "documents_documentimage", "documents_versionimage", "image_id", questions).await?;
    let videos = media(pool, "documents_documentvideo", "documents_versionvideo", "video_id", "").await?;
    let parts = [
        ("database", database),
        ("versions_current", current),
        ("versions_old", old),
        ("images", images[..3].iter().sum()),
        ("videos", videos[..3].iter().sum()),
        ("trash", trashed + images[3] + videos[3]),
    ];
    let used: i64 = parts.iter().map(|part| part.1).sum();
    let limit = site.storage_limit;
    let kinds = |[current, old, unused, trash]: [i64; 4]| json!({ "current": current, "old": old, "unused": unused, "trash": trash });
    let limits: Map<String, Value> = KINDS
        .iter()
        .map(|&(kind, label, min, max, default)| {
            let mb = megabytes(&mut site, kind, default);
            (kind.into(), json!({ "label": label, "mb": mb, "min": min, "max": max, "default": default }))
        })
        .collect();
    web::ok(json!({
        "limit": limit, "used": used, "parts": parts.iter().map(|(name, size)| (name.to_string(), json!(size))).collect::<Map<_, _>>(),
        "images": kinds(images), "videos": kinds(videos),
        "share": limit.filter(|&limit| limit != 0).map(|limit| used as f64 / limit as f64), "level": level(used, limit), "disk": disk(app),
        "min_free_bytes": LEAST_FREE, "file_limits": limits,
    }))
}

fn megabytes(site: &mut Site, kind: &str, default: i64) -> i64 {
    site.own_limit(kind).filter(|&mb| mb != 0).map_or(default, i64::from)
}

/// 整體的上限，和每種檔案的上限；null 是沒有上限或回到預設。
pub async fn storage(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    if visit.method != Method::PUT {
        return report(&app).await;
    }
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let limit = fields.has("limit").then(|| fields.number("limit", Some((LEAST_LIMIT, MOST_LIMIT)), true));
    let own = fields.inner("file_limits");
    if own == Some(None) {
        fields.given("file_limits", false);
    }
    let own = own.flatten();
    let mut wanted = Vec::new();
    if let Some(own) = &own {
        let mut inside = Fields::of(own);
        for (kind, _, min, max, default) in KINDS {
            if inside.has(kind) {
                wanted.push((kind, default, inside.number(kind, Some((min, max)), true)));
            }
        }
        if !inside.errors.is_empty() {
            let errors = std::mem::take(&mut inside.errors);
            fields.errors.insert("file_limits".into(), Value::Object(errors));
        }
    }
    fields.done()?;
    if limit.is_none() && own.is_none() {
        return Err(Error::Invalid(json!({ "non_field_errors": ["請提供要修改的上限。"] })));
    }
    let mut db = app.pool.begin().await?;
    let mut site = Site::lock(&mut db).await?;
    let mut changed = false;
    if let Some(limit) = limit
        && site.storage_limit != limit
    {
        let details = json!({ "limit": { "from": site.storage_limit, "to": limit } });
        audit(&mut db, "storage_limit_updated", user.id, Some(user.id), details).await?;
        site.storage_limit = limit;
        changed = true;
    }
    let mut changes = Map::new();
    for (kind, default, value) in wanted {
        // 和預設相同時不存，以後改預設值才會跟著變。
        let value = value.filter(|&value| value != default);
        let stored = value.map(|value| value as i16);
        if *site.own_limit(kind) != stored {
            changes.insert(kind.into(), json!({ "from": megabytes(&mut site, kind, default), "to": value.unwrap_or(default) }));
            *site.own_limit(kind) = stored;
        }
    }
    if !changes.is_empty() {
        audit(&mut db, "file_limits_updated", user.id, Some(user.id), json!({ "limits": changes })).await?;
        changed = true;
    }
    if changed {
        site.save(&mut db, &user).await?;
    }
    db.commit().await?;
    report(&app).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_well() {
        assert_eq!([label(1), label(50 * 1024 * 1024), label(1 << 30), label(3 << 29)], ["1 MB", "50 MB", "1.0 GB", "1.5 GB"]);
    }
}
