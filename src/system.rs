//! 系統狀態與「立即執行維護」。對應 hub/system.py、hub/maintenance.py 與 documents/maintenance.py。
//! 只回報數字，不透露路徑、主機名稱或密鑰。

use std::{collections::HashSet, fs, path::Path};

use axum::extract::State;
use chrono::{DateTime, Duration, Utc};
use serde_json::{Map, Value, json};
use sqlx::{AssertSqlSafe, PgPool, types::Json};
use uuid::Uuid;

use crate::{
    App, backups, comments,
    documents::KINDS,
    face_admin, files, images, messaging, pdf, quota,
    site::Site,
    trash,
    users::audit,
    versions, videos,
    visit::Visit,
    web::{self, Answer, Error},
};

/// 背景服務多久沒有回報就當成停了。
pub fn is_online(seen: Option<DateTime<Utc>>) -> bool {
    seen.is_some_and(|seen| Utc::now() - seen < Duration::minutes(2))
}

/// `counted` 決定算哪些；大小一律是全部。
async fn count_and_bytes(pool: &PgPool, table: &str, counted: &str) -> sqlx::Result<(i64, i64)> {
    let sql = format!(
        "SELECT count(*) FILTER (WHERE {counted}), coalesce(sum(m.size), 0)::bigint FROM {table} m JOIN documents_document d ON d.id = m.document_id"
    );
    sqlx::query_as(AssertSqlSafe(sql)).fetch_one(pool).await
}

/// 每種文件有幾份、幾份已公開，不含回收桶。
async fn kinds(pool: &PgPool) -> sqlx::Result<Value> {
    let counts = KINDS.map(|(kind, which)| {
        format!(
            "'{kind}', json_build_object('documents', count(*) FILTER (WHERE {which}), 'published', count(p.document_id) FILTER (WHERE {which}))"
        )
    });
    let sql = format!(
        "SELECT json_build_object({}) FROM documents_document d LEFT JOIN documents_articlepublication p ON p.document_id = d.id
         WHERE NOT d.is_trashed",
        counts.join(", ")
    );
    Ok(sqlx::query_scalar::<_, Json<Value>>(AssertSqlSafe(sql)).fetch_one(pool).await?.0)
}

/// 需要管理員注意的事。
fn warnings(report: &Value) -> Vec<Value> {
    let mut notes = Vec::new();
    let mut note = |level: &str, key: &str, text: String| notes.push(json!({ "level": level, "key": key, "text": text }));
    let number = |path: &str| report.pointer(path).and_then(Value::as_i64).unwrap_or(0);
    let text = |path: &str| report.pointer(path).and_then(Value::as_str).filter(|text| !text.is_empty());
    let is = |path: &str| report.pointer(path).and_then(Value::as_bool).unwrap_or(false);
    if number("/jobs/pending_deletions") > 0 {
        let count = number("/jobs/pending_deletions");
        note(
            "warning",
            "pending_deletions",
            format!("有 {count} 個永久刪除的檔案清理還沒完成。重新啟動服務時會自動重試，也可以按「背景工作」的「立即執行維護」。"),
        );
    }
    if number("/jobs/unindexed_documents") > 0 {
        let count = number("/jobs/unindexed_documents");
        note(
            "warning",
            "unindexed",
            format!("有 {count} 份文件的目前版本還沒有搜尋索引，搜尋時可能找不到內文。可以按「背景工作」的「立即執行維護」補建。"),
        );
    }
    if number("/maintenance/results/storage/missing") > 0 {
        let count = number("/maintenance/results/storage/missing");
        note(
            "danger",
            "missing_files",
            format!(
                "上次維護檢查發現 {count} 個文件或圖片檔案遺失，請從備份還原，並在主機上執行 `check_document_storage` 查看是哪些檔案。"
            ),
        );
    }
    if (number("/storage/disk/free_bytes") as f64) < number("/storage/disk/total_bytes") as f64 * 0.1 {
        note("danger", "low_disk", "文件儲存空間所在的磁碟剩餘不到 10%。".into());
    }
    let full = match text("/storage/limit_level") {
        Some("notice") => Some(("warning", "儲存空間已用超過 80%。")),
        Some("warning") => Some(("danger", "儲存空間已用超過 90%，接近上限。")),
        Some(_) => Some(("danger", "儲存空間已達上限，新的上傳會被拒絕。")),
        None => None,
    };
    if let Some((level, said)) = full {
        note(level, "storage_limit", format!("{said}可以在「儲存空間」查看各類檔案的用量，清空回收桶或刪除不需要的舊版本與影片。"));
    }
    if let Some(error) = text("/backup/last_failed") {
        note("danger", "backup_failed", format!("最近一次備份失敗：{error} 請到「維護與備份」重新備份。"));
    }
    let fixed = [
        (is("/backup/overdue"), "warning", "backup_overdue", "自動備份已經超過兩個週期沒有成功。請到「維護與備份」查看原因。"),
        (
            is("/backup/worker_stopped"),
            "warning",
            "backup_service",
            "backup 服務超過兩分鐘沒有回應，現在無法備份。請在主機上執行 sudo ./start.sh。",
        ),
        (
            is("/messaging/messenger_stopped"),
            "warning",
            "messenger_stopped",
            "messenger 服務超過兩分鐘沒有回應，Telegram 通知暫時不會送出。請在主機上執行 sudo ./start.sh。",
        ),
        (
            text("/messaging/bot_problem") == Some("undecryptable"),
            "warning",
            "messenger_token",
            "Telegram Bot token 無法解密（可能是從別台主機的備份還原），通知已停用。請到「通知」重新填入。",
        ),
        (
            text("/messaging/bot_problem") == Some("invalid"),
            "warning",
            "messenger_token",
            "Telegram 不接受目前的 Bot token，通知已停用。請到「通知」更換。",
        ),
        (
            is("/faces/faces_stopped"),
            "warning",
            "faces_stopped",
            "faces 服務超過兩分鐘沒有回應，新的照片暫時不會辨識人臉。請在主機上執行 sudo ./start.sh。",
        ),
        (
            text("/faces/ai_problem") == Some("unreachable"),
            "warning",
            "ai_unreachable",
            "連不到 ai 服務，人臉辨識暫停。請在主機上執行 sudo ./start.sh。",
        ),
        (
            text("/faces/ai_problem") == Some("model_missing"),
            "warning",
            "ai_model_missing",
            "人臉辨識已開啟，但 ai 服務還沒有模型。請到「AI」重新下載。",
        ),
        (
            number("/members/active_admins") < 2,
            "info",
            "single_admin",
            "目前只有一位使用中的 Admin。停用帳號、重設雙因素驗證等操作需要另一位 Admin 才能對這位 Admin 執行。",
        ),
        (!is("/config/smtp"), "info", "smtp", "尚未設定 SMTP：邀請、密碼重設與通知信只會寫入伺服器的檔案，不會寄出。"),
        (
            is("/config/https") && !is("/config/mfa_key"),
            "danger",
            "mfa_key",
            "已使用 HTTPS 對外，但沒有設定 MFA_ENCRYPTION_KEY，雙因素驗證金鑰目前由 Django 密鑰衍生。",
        ),
    ];
    for (_, level, key, said) in fixed.into_iter().filter(|one| one.0) {
        note(level, key, said.into());
    }
    notes
}

pub async fn status(State(app): State<App>) -> Answer {
    let pool = &app.pool;
    let site = Site::current(pool).await?;
    let (active, trashed, published, collections, tags): (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE NOT is_trashed), count(*) FILTER (WHERE is_trashed),
            (SELECT count(*) FROM documents_articlepublication p JOIN documents_document d ON d.id = p.document_id WHERE NOT d.is_trashed),
            (SELECT count(*) FROM documents_category), (SELECT count(*) FROM documents_tag) FROM documents_document",
    )
    .fetch_one(pool)
    .await?;
    let before = Utc::now() - images::grace();
    let versions = count_and_bytes(pool, "documents_version", "true").await?;
    let images = count_and_bytes(pool, "documents_documentimage", "NOT d.is_trashed").await?;
    let videos = count_and_bytes(pool, "documents_documentvideo", "NOT d.is_trashed").await?;
    let unused_images: (i64, i64) = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT count(*), coalesce(sum(i.size), 0)::bigint FROM documents_documentimage i WHERE {}",
        images::UNUSED
    )))
    .bind(before)
    .fetch_one(pool)
    .await?;
    let unused_videos: (i64, i64) = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT count(*), coalesce(sum(v.size), 0)::bigint FROM documents_documentvideo v WHERE {}",
        videos::UNUSED
    )))
    .bind(before)
    .fetch_one(pool)
    .await?;
    let (pending, oldest, unindexed, mfa): (i64, Option<DateTime<Utc>>, i64, i64) = sqlx::query_as(
        "SELECT count(*), min(created_at), (SELECT count(*) FROM documents_version v JOIN documents_document d ON d.current_version_id = v.id
                WHERE v.search_text IS NULL AND NOT d.is_trashed AND v.document_id = d.id),
            (SELECT count(DISTINCT user_id) FROM mfa_authenticator) FROM documents_pendingdocumentdeletion",
    )
    .fetch_one(pool)
    .await?;
    let people: Json<Value> = sqlx::query_scalar(
        "SELECT json_build_object('total', count(*), 'active', count(*) FILTER (WHERE is_active AND NOT pending_activation),
            'pending', count(*) FILTER (WHERE pending_activation), 'disabled', count(*) FILTER (WHERE NOT is_active AND NOT pending_activation),
            'by_role', json_build_object('admin', count(*) FILTER (WHERE role = 'admin'), 'editor', count(*) FILTER (WHERE role = 'editor'),
                'viewer', count(*) FILTER (WHERE role = 'viewer')),
            'active_admins', count(*) FILTER (WHERE role = 'admin' AND is_active AND NOT pending_activation)) FROM users_user",
    )
    .fetch_one(pool)
    .await?;
    let mut members = people.0;
    members["mfa_enabled"] = json!(mfa);
    let database: i64 = sqlx::query_scalar("SELECT pg_database_size(current_database())").fetch_one(pool).await?;
    let used = quota::used(pool).await?;
    let config = &app.config;
    let mut report = json!({
        "generated_at": web::time(Utc::now()),
        "content": {
            "documents": active, "trashed": trashed, "versions": versions.0, "published": published, "collections": collections,
            "tags": tags, "images": images.0, "videos": videos.0, "kinds": kinds(pool).await?,
        },
        "storage": {
            "versions_bytes": versions.1, "images_bytes": images.1, "videos_bytes": videos.1, "database_bytes": database,
            "disk": quota::disk(&app), "limit_bytes": site.storage_limit, "counted_bytes": used,
            "limit_level": quota::level(used, site.storage_limit),
        },
        "members": members,
        "jobs": {
            "pending_deletions": pending, "oldest_pending_deletion": oldest.map(web::time),
            "unused_images": unused_images.0, "unused_images_bytes": unused_images.1,
            "unused_videos": unused_videos.0, "unused_videos_bytes": unused_videos.1, "unindexed_documents": unindexed,
        },
        "config": {
            "https": config.is_https(), "google_login": config.google.is_some(), "smtp": config.smtp.is_some(), "mfa_key": config.has_mfa_key,
            "html_preview": config.local_html_preview, "file_limits": site.file_limits(config.max_batch), "max_batch": config.max_batch,
        },
        "maintenance": last_run(pool).await?,
        "backup": backups::health(pool).await?,
        "messaging": messaging::health(&app).await?,
        "faces": face_admin::health(pool).await?,
    });
    report["warnings"] = json!(warnings(&report));
    web::ok(report)
}

// ---- 立即執行維護 ---------------------------------------------------------------------------

async fn last_run(pool: &PgPool) -> sqlx::Result<Option<Value>> {
    let found: Option<(DateTime<Utc>, Option<String>, Json<Value>)> = sqlx::query_as(
        "SELECT a.created_at, coalesce(nullif(u.display_name, ''), u.username), a.metadata FROM users_auditlog a
         LEFT JOIN users_user u ON u.id = a.actor_id WHERE a.action = 'maintenance_run' ORDER BY a.created_at DESC LIMIT 1",
    )
    .fetch_optional(pool)
    .await?;
    Ok(found.map(|(at, actor, Json(details))| {
        json!({ "at": web::time(at), "actor": actor, "results": details.get("maintenance").cloned().unwrap_or(json!({})) })
    }))
}

/// 之前刪不掉的檔案再試一次。
pub async fn retry_deletions(app: &App) -> Result<Value, Error> {
    let waiting: Vec<Uuid> = sqlx::query_scalar("SELECT document_id FROM documents_pendingdocumentdeletion").fetch_all(&app.pool).await?;
    let (mut done, mut failed) = (0, 0);
    for document in waiting {
        if trash::finish(app, document).await? { done += 1 } else { failed += 1 }
    }
    Ok(json!({ "done": done, "failed": failed }))
}

/// 補上目前版本還沒有的搜尋文字。
pub async fn index_missing(app: &App) -> Result<Value, Error> {
    let waiting: Vec<(Uuid, Uuid, String, String)> = sqlx::query_as(
        "SELECT v.id, d.id, v.path, d.format FROM documents_version v JOIN documents_document d ON d.current_version_id = v.id
         WHERE v.search_text IS NULL AND v.document_id = d.id",
    )
    .fetch_all(&app.pool)
    .await?;
    let (mut indexed, mut failed) = (0, 0);
    for (version, document, path, format) in waiting {
        let root = app.config.documents.clone();
        let text = files::work(move || {
            let content = files::read_version(&root, document, version, &path)?;
            if format == "pdf" {
                return pdf::extract(&root.join(path)).map(|found| Some(found.0));
            }
            Ok(String::from_utf8(content).ok().map(|text| files::searchable(&text, &format)))
        })
        .await;
        let Ok(Some(text)) = text else {
            eprintln!("無法建立版本 {version} 的搜尋文字");
            failed += 1;
            continue;
        };
        let sql = "UPDATE documents_version SET search_text = $2 WHERE id = $1 AND search_text IS NULL";
        indexed += sqlx::query(sql).bind(version).bind(text).execute(&app.pool).await?.rows_affected();
    }
    Ok(json!({ "indexed": indexed, "failed": failed }))
}

/// versions/、images/ 和 videos/ 裡實際有的檔案。還在收的影片和等待刪除的文件不算。
fn present(root: &Path, pending: &HashSet<String>) -> HashSet<String> {
    let names = |folder: &Path| -> Vec<String> {
        fs::read_dir(folder).into_iter().flatten().flatten().filter_map(|entry| entry.file_name().into_string().ok()).collect()
    };
    let mut found = HashSet::new();
    for kind in ["versions", "images", "videos"] {
        for document in names(&root.join(kind)).into_iter().filter(|name| !pending.contains(name)) {
            let folder = root.join(kind).join(&document);
            let own = names(&folder).into_iter().filter(|name| !name.starts_with(".upload-") && folder.join(name).is_file());
            found.extend(own.map(|name| format!("{kind}/{document}/{name}")));
        }
    }
    found
}

/// 資料庫記錄的檔案和實際的檔案，哪些對不起來。
pub struct Compared {
    pub checked: usize,
    pub missing: Vec<String>,
    pub unreferenced: Vec<String>,
    /// 結束以前，不會有檔案寫入或刪除。
    pub lock: sqlx::Transaction<'static, sqlx::Postgres>,
}

pub async fn compare_files(app: &App) -> Result<Compared, Error> {
    let mut db = app.pool.begin().await?;
    versions::lock_files(&mut db).await?;
    let expected: HashSet<String> = sqlx::query_scalar(
        "SELECT path FROM documents_version UNION ALL SELECT 'images/' || document_id || '/' || id || '.' || format FROM documents_documentimage
         UNION ALL SELECT 'videos/' || document_id || '/' || id || '.' || format FROM documents_documentvideo",
    )
    .fetch_all(&mut *db)
    .await?
    .into_iter()
    .collect();
    let pending: Vec<Uuid> = sqlx::query_scalar("SELECT document_id FROM documents_pendingdocumentdeletion").fetch_all(&mut *db).await?;
    let pending: HashSet<String> = pending.iter().map(Uuid::to_string).collect();
    let root = app.config.documents.clone();
    let present = files::work(move || Ok(present(&root, &pending))).await?;
    let sorted = |mut paths: Vec<String>| {
        paths.sort();
        paths
    };
    Ok(Compared {
        checked: expected.len(),
        missing: sorted(expected.difference(&present).cloned().collect()),
        unreferenced: sorted(present.difference(&expected).cloned().collect()),
        lock: db,
    })
}

/// 資料庫記錄的檔案和實際的檔案是不是一樣。只回報數量。
pub async fn check_storage(app: &App) -> Result<Value, Error> {
    let found = compare_files(app).await?;
    found.lock.commit().await?;
    let missing = found.missing.len();
    if missing > 0 {
        eprintln!("檔案檢查：少了 {missing} 個檔案");
    }
    Ok(json!({ "checked": found.checked, "missing": missing, "unreferenced": found.unreferenced.len() }))
}

fn removed((count, bytes): (usize, i64)) -> Value {
    json!({ "removed": count, "bytes": bytes })
}

/// 一次只能有一個在執行。其中一步失敗不影響其他的。
pub async fn maintenance(State(app): State<App>, visit: Visit) -> Answer {
    let user = visit.member()?;
    let Ok(_running) = app.limits.maintenance.try_lock() else {
        return Err(Error::Status(axum::http::StatusCode::CONFLICT, "維護作業正在執行中，請稍後再試。".into()));
    };
    let started = Utc::now();
    let mut results = Map::new();
    for step in ["deletions", "index", "images", "videos", "comments", "storage"] {
        let result = match step {
            "deletions" => retry_deletions(&app).await,
            "index" => index_missing(&app).await,
            "images" => images::collect(&app).await.map(removed).map_err(Error::from),
            "videos" => videos::collect(&app).await.map(removed).map_err(Error::from),
            "comments" => comments::purge(&app.pool).await.map(|count| json!({ "removed": count })).map_err(Error::from),
            _ => check_storage(&app).await,
        };
        let result = result.unwrap_or_else(|error| {
            // 轉成回應時會寫進記錄。
            let _ = axum::response::IntoResponse::into_response(error);
            eprintln!("維護的 {step} 這一步失敗");
            json!({ "error": true })
        });
        results.insert(step.into(), result);
    }
    let mut db = app.pool.acquire().await?;
    audit(&mut db, "maintenance_run", user.id, Some(user.id), json!({ "maintenance": results })).await?;
    web::ok(json!({ "started_at": web::time(started), "finished_at": web::time(Utc::now()), "results": results }))
}
