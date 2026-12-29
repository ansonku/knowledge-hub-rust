//! 上傳前確認空間：網站設定的上限，以及磁碟至少要留多少。

use axum::{Json, http::StatusCode, response::IntoResponse};
use serde_json::json;

use crate::{App, site::Site, web::Error};

const GB: f64 = 1024.0 * 1024.0 * 1024.0;
const LEAST_FREE: u64 = 2 * 1024 * 1024 * 1024;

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
    // 資料庫、所有版本（包括舊的和回收桶裡的）、圖片和影片。
    let used: i64 = sqlx::query_scalar(
        "SELECT (pg_database_size(current_database()) + coalesce((SELECT sum(size) FROM documents_version), 0)
            + coalesce((SELECT sum(size) FROM documents_documentimage), 0)
            + coalesce((SELECT sum(size) FROM documents_documentvideo), 0))::bigint",
    )
    .fetch_one(&app.pool)
    .await?;
    if used + incoming > limit {
        return Err(full(format!("儲存空間已達上限（已用 {}／上限 {}），請聯絡管理員。", label(used), label(limit))));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_well() {
        assert_eq!([label(1), label(50 * 1024 * 1024), label(1 << 30), label(3 << 29)], ["1 MB", "50 MB", "1.0 GB", "1.5 GB"]);
    }
}
