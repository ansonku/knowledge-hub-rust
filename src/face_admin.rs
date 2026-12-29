//! 管理中心 › 系統 › AI。對應 faces/api.py，只給管理員。

use axum::extract::{Request, State};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    App,
    ai::{self, Failure},
    connections,
    faces::{self, MAX_YAW, MIN_BLUR, MIN_SCORE, Reported, Settings, moment},
    input::{Input, one},
    system::is_online,
    users::{User, audit},
    visit::Visit,
    web::{self, Answer, Error},
};

/// 系統狀態：開啟時，faces 服務停了或連不上 ai 服務就要提醒。
pub async fn health(pool: &PgPool) -> sqlx::Result<Value> {
    let mut db = pool.acquire().await?;
    let (settings, state) = (Settings::current(&mut db).await?, Reported::current(&mut db).await?);
    if !settings.enabled {
        return Ok(json!({ "faces_stopped": false, "ai_problem": null }));
    }
    let problem = Some(state.ai_state).filter(|state| ["unreachable", "model_missing"].contains(&state.as_str()));
    Ok(json!({ "faces_stopped": state.seen_at.is_some() && !is_online(state.seen_at), "ai_problem": problem }))
}

/// ai 服務怎麼說這組模型；沒有回應時是 null。
async fn model_info(app: &App, package: &str) -> Value {
    let Ok(listed) = ai::models(app).await else { return Value::Null };
    let models = listed["models"].as_array().cloned().unwrap_or_default();
    models.into_iter().find(|model| model["name"] == package).unwrap_or_default()
}

async fn progress(pool: &PgPool) -> sqlx::Result<Value> {
    const RECENT: i64 = 200;
    const FAILURES: i64 = 20;
    let (total, done, failed, retrying): (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM documents_documentimage i JOIN documents_document d ON d.id = i.document_id WHERE d.presentation <> 'mistakes'),
            count(*) FILTER (WHERE status = 'done'), count(*) FILTER (WHERE status = 'failed'), count(*) FILTER (WHERE status = 'retry')
         FROM faces_imagefacestate",
    )
    .fetch_one(pool)
    .await?;
    let waiting = (total - done - failed).max(0);
    let average: Option<f64> = sqlx::query_scalar(
        "SELECT avg(duration_ms)::float8 FROM (SELECT duration_ms FROM faces_imagefacestate
            WHERE status = 'done' AND duration_ms IS NOT NULL ORDER BY processed_at DESC LIMIT $1) recent",
    )
    .bind(RECENT)
    .fetch_one(pool)
    .await?;
    let average = average.filter(|average| *average > 0.0);
    let (all, unclear, suggested, people): (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE NOT usable), count(*) FILTER (WHERE state = 'suggested'), (SELECT count(*) FROM faces_person)
         FROM faces_face",
    )
    .fetch_one(pool)
    .await?;
    type Failed = (Uuid, Uuid, String, String, DateTime<Utc>);
    let failures: Vec<Failed> = sqlx::query_as(
        "SELECT s.image_id, d.id, d.title, s.error, s.processed_at FROM faces_imagefacestate s
         JOIN documents_documentimage i ON i.id = s.image_id JOIN documents_document d ON d.id = i.document_id
         WHERE s.status = 'failed' ORDER BY s.processed_at DESC LIMIT $1",
    )
    .bind(FAILURES)
    .fetch_all(pool)
    .await?;
    let failures = failures
        .into_iter()
        .map(|(image, document, title, error, at)| json!({ "image": image, "document": document, "title": title, "error": error, "at": web::time(at) }));
    Ok(json!({
        "images": total, "done": done, "failed": failed, "retrying": retrying, "waiting": waiting,
        "average_ms": average.map(|average| average.round_ties_even() as i64),
        "remaining_seconds": (waiting as f64 * average.unwrap_or(0.0) / 1000.0).round_ties_even() as i64,
        "faces": all, "unclear": unclear, "people": people, "suggested": suggested,
        "failures": failures.collect::<Vec<_>>(),
    }))
}

async fn overview(app: &App, user: &User) -> Answer {
    let (settings, state) = {
        let mut db = app.pool.acquire().await?;
        (Settings::current(&mut db).await?, Reported::current(&mut db).await?)
    };
    let package = faces::package(&settings.package);
    web::ok(json!({
        "settings": {
            "enabled": settings.enabled, "paused": settings.paused, "package": settings.package,
            "threshold": settings.threshold, "margin": settings.margin, "min_size": settings.min_size,
        },
        "service": {
            "online": is_online(state.seen_at), "seen_at": moment(state.seen_at), "ai_state": state.ai_state,
            "ai_detail": state.ai_detail, "memory_bytes": state.ai_memory_bytes, "loaded": state.ai_loaded,
        },
        "model": model_info(app, &settings.package).await,
        "package": {
            "name": settings.package, "size": package.as_ref().map(|package| package.size),
            "detector": package.as_ref().map_or("", |package| package.detector),
            "recognizer": package.as_ref().map_or("", |package| package.recognizer),
        },
        "limits": { "min_score": MIN_SCORE, "min_blur": MIN_BLUR, "max_yaw": MAX_YAW },
        "progress": progress(&app.pool).await?,
        "mfa": user.totp(&app.pool).await?.is_some(),
    }))
}

pub async fn show(State(app): State<App>, visit: Visit) -> Answer {
    overview(&app, &*visit.member()?).await
}

pub async fn update(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let enabled = fields.flag("enabled", false);
    let paused = fields.flag("paused", false);
    let threshold = fields.decimal("threshold", (0.3, 0.8), false);
    let margin = fields.decimal("margin", (0.0, 0.2), false);
    let min_size = if fields.has("min_size") { fields.number("min_size", Some((20, 400)), false) } else { None };
    fields.done()?;
    let mut db = app.pool.begin().await?;
    Settings::current(&mut db).await?;
    let before: Settings = sqlx::query_as("SELECT * FROM faces_facesettings WHERE id = 1 FOR UPDATE").fetch_one(&mut *db).await?;
    let after = Settings {
        enabled: enabled.unwrap_or(before.enabled),
        paused: paused.unwrap_or(before.paused),
        threshold: threshold.unwrap_or(before.threshold),
        margin: margin.unwrap_or(before.margin),
        min_size: min_size.map_or(before.min_size, |size| size as i16),
        package: before.package.clone(),
    };
    sqlx::query(
        "UPDATE faces_facesettings SET enabled = $1, paused = $2, threshold = $3, margin = $4, min_size = $5, updated_at = now(), updated_by_id = $6
         WHERE id = 1",
    )
    .bind(after.enabled)
    .bind(after.paused)
    .bind(after.threshold)
    .bind(after.margin)
    .bind(after.min_size)
    .bind(user.id)
    .execute(&mut *db)
    .await?;
    let mut changed = Map::new();
    let mut note = |name: &str, is_changed: bool, value: Value| {
        if is_changed {
            changed.insert(name.into(), value);
        }
    };
    note("paused", before.paused != after.paused, json!(after.paused));
    note("threshold", before.threshold != after.threshold, json!(after.threshold));
    note("margin", before.margin != after.margin, json!(after.margin));
    note("min_size", before.min_size != after.min_size, json!(after.min_size));
    if before.min_size != after.min_size {
        // 哪些臉夠清楚跟著改。
        sqlx::query(
            "UPDATE faces_face SET usable = NOT usable
             WHERE usable <> (score >= $1 AND size >= $2 AND blur >= $3 AND yaw BETWEEN -$4::float8 AND $4::float8)",
        )
        .bind(MIN_SCORE)
        .bind(i32::from(after.min_size))
        .bind(MIN_BLUR)
        .bind(MAX_YAW)
        .execute(&mut *db)
        .await?;
    }
    if changed.keys().any(|name| name != "paused") {
        faces::reset(&mut db).await?;
    }
    let is_switched = before.enabled != after.enabled;
    if is_switched {
        let action = if after.enabled { "face_recognition_enabled" } else { "face_recognition_disabled" };
        audit(&mut db, action, user.id, Some(user.id), json!({})).await?;
    } else if !changed.is_empty() {
        audit(&mut db, "face_settings_updated", user.id, Some(user.id), Value::Object(changed)).await?;
    }
    db.commit().await?;
    if is_switched && after.enabled {
        start_download(&app, &after.package).await?;
    }
    overview(&app, &user).await
}

pub async fn delete(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    connections::confirm(&visit, &user, &input.shown("code"), &input.shown("password")).await?;
    let mut db = app.pool.begin().await?;
    faces::delete_all(&mut db, user.id).await?;
    db.commit().await?;
    overview(&app, &user).await
}

async fn start_download(app: &App, package: &str) -> Result<(), Error> {
    ai::download(app, package).await.map(drop).map_err(|failure| {
        let problem = match &failure {
            Failure::Unreachable(_) => {
                "已開啟，但現在連不到 ai 服務，無法下載模型。請確認主機上的 ai 服務在執行（sudo ./start.sh）。".to_string()
            }
            Failure::Refused { .. } => format!("ai 服務無法下載模型：{}", failure.text()),
        };
        Error::Invalid(json!({ "detail": problem }))
    })
}

pub async fn download(State(app): State<App>, visit: Visit) -> Answer {
    start_download(&app, &Settings::read(&app.pool).await?.package).await?;
    overview(&app, &*visit.member()?).await
}

/// 全部重新處理，或只重試失敗的。已命名的臉會保留名字。
pub async fn reprocess(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    let scope = input.raw("scope").cloned().unwrap_or(json!("failed"));
    let scope = one(&scope, |fields, name| fields.choice(name, &["all", "failed"], true, false)).map_err(Error::Invalid)?;
    let mut db = app.pool.begin().await?;
    let sql = "DELETE FROM faces_imagefacestate WHERE $1 OR status = 'failed'";
    let count = sqlx::query(sql).bind(scope == "all").execute(&mut *db).await?.rows_affected();
    if scope == "all" {
        audit(&mut db, "face_reprocess_all", user.id, Some(user.id), json!({ "images": count })).await?;
    }
    db.commit().await?;
    overview(&app, &user).await
}
