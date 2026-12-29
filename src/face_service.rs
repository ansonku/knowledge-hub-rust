//! faces 服務：把還沒看過的圖片送給 ai 服務，存下找到的臉，並建議可能是誰。對應 faces/service.py。
//! 執行：km-rust faces。向量放在這個程式的記憶體裡，所以只能有一個，執行時握著資料庫的鎖。

use std::{
    collections::{HashMap, HashSet},
    io,
    time::{Duration, Instant},
};

use chrono::{Duration as Span, Utc};
use sqlx::{Connection, FromRow, PgConnection, types::Json};
use uuid::Uuid;

use crate::{
    App,
    ai::{self, Analysis, Failure},
    face_index::{Changes, Index, State, Suggestion},
    faces::{self, Reported, Settings},
    files, images, pictures,
    web::Error,
};

const LOCK: i64 = 0x4B48_4643; // "KHFC"，和 Django 版同一把
const IDLE: u64 = 10;
const WAIT: u64 = 30;
/// 第幾次失敗之後等幾分鐘；用完就不再試。
const RETRIES: [i64; 3] = [1, 10, 60];
/// 兩次看同一張圖片，位置重疊這麼多就是同一張臉。
const SAME_FACE: f64 = 0.5;

#[derive(FromRow)]
struct Picture {
    id: Uuid,
    document_id: Uuid,
    format: String,
}

#[derive(FromRow)]
struct Old {
    id: i64,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    state: String,
    person_id: Option<i64>,
    rejected: Vec<i64>,
}

impl Old {
    fn is_open(&self) -> bool {
        matches!(self.state.as_str(), "unnamed" | "suggested")
    }

    /// 重疊的面積佔兩個框合起來的多少。
    fn overlap(&self, [x, y, width, height]: [f64; 4]) -> f64 {
        let across = (self.x + self.width).min(x + width) - self.x.max(x);
        let down = (self.y + self.height).min(y + height) - self.y.max(y);
        let inside = across.max(0.0) * down.max(0.0);
        let whole = self.width * self.height + width * height - inside;
        if whole > 0.0 { inside / whole } else { 0.0 }
    }
}

struct Service {
    app: App,
    index: Option<Index>,
    lock: Option<PgConnection>,
    timers: HashMap<&'static str, Instant>,
    /// ai 服務上次可以使用。
    is_ready: bool,
}

pub async fn run(app: App) -> Result<(), Error> {
    let mut service = Service { app, index: None, lock: None, timers: HashMap::new(), is_ready: false };
    println!("faces 服務已啟動");
    loop {
        if !service.acquire().await {
            println!("另一個 faces 服務正在執行，或連不上資料庫，30 秒後再試");
            pause(WAIT).await;
            continue;
        }
        let wait = service.step().await.unwrap_or_else(|error| {
            // 下一輪從頭開始。
            eprintln!("faces 服務發生錯誤：{error:?}");
            (service.index, service.is_ready) = (None, false);
            WAIT
        });
        pause(wait).await;
    }
}

async fn pause(seconds: u64) {
    tokio::time::sleep(Duration::from_secs(seconds)).await;
}

fn short(text: &str) -> String {
    text.chars().take(500).collect()
}

impl Service {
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

    /// 做一輪，回傳要等幾秒再做下一輪。
    async fn step(&mut self) -> Result<u64, Error> {
        if self.is_due("heartbeat", 15) {
            Reported::current(&mut *self.app.pool.acquire().await?).await?;
            sqlx::query("UPDATE faces_faceservicestate SET seen_at = now() WHERE id = 1").execute(&self.app.pool).await?;
        }
        let settings = Settings::read(&self.app.pool).await?;
        if !settings.enabled {
            self.report("disabled", "").await?;
            sqlx::query(
                "UPDATE faces_facejob SET status = 'failed', error = '人臉辨識已關閉', finished_at = now() WHERE status = 'pending'",
            )
            .execute(&self.app.pool)
            .await?;
            (self.index, self.is_ready) = (None, false);
            return Ok(WAIT);
        }
        self.update_index(&settings).await?;
        self.answer_jobs(&settings).await?;
        if self.is_due("housekeeping", 3600) {
            self.housekeeping().await?;
        }
        if settings.paused {
            self.report("paused", "").await?;
            return Ok(IDLE);
        }
        if !self.is_ready || self.is_due("health", 30) {
            self.is_ready = self.check_ai(&settings).await?;
            if !self.is_ready {
                return Ok(WAIT);
            }
        }
        let Some(picture) = self.waiting().await? else { return Ok(IDLE) };
        self.is_ready = self.process(&picture, &settings).await?;
        if !self.is_ready {
            return Ok(WAIT);
        }
        if let Some(index) = &mut self.index {
            index.catch_up(&self.app.pool).await?;
        }
        Ok(0)
    }

    // ---- 狀態 ------------------------------------------------------------------------------

    async fn report(&self, state: &str, detail: &str) -> sqlx::Result<()> {
        Reported::current(&mut *self.app.pool.acquire().await?).await?;
        let sql = "UPDATE faces_faceservicestate SET ai_state = $1, ai_detail = $2 WHERE id = 1";
        sqlx::query(sql).bind(state).bind(short(detail)).execute(&self.app.pool).await.map(drop)
    }

    /// ai 服務有回應，而且模型已經下載。
    async fn check_ai(&self, settings: &Settings) -> Result<bool, Error> {
        let health = match ai::health(&self.app).await {
            Ok(health) => health,
            Err(failure) => {
                self.report("unreachable", failure.text()).await?;
                return Ok(false);
            }
        };
        let model = &health["models"][&settings.package];
        let is_ready = model["downloaded"] == true;
        self.report(if is_ready { "ok" } else { "model_missing" }, "").await?;
        sqlx::query("UPDATE faces_faceservicestate SET ai_memory_bytes = $1, ai_loaded = $2 WHERE id = 1")
            .bind(health["memory_bytes"].as_i64())
            .bind(model["loaded"] == true)
            .execute(&self.app.pool)
            .await?;
        Ok(is_ready)
    }

    // ---- 比對 ------------------------------------------------------------------------------

    async fn update_index(&mut self, settings: &Settings) -> Result<(), Error> {
        let recognizer = faces::recognizer(&settings.package);
        let changes = match &mut self.index {
            Some(index) if index.recognizer == recognizer => index.catch_up(&self.app.pool).await?,
            _ => {
                self.index = Some(Index::load(&self.app.pool, recognizer).await?);
                Changes::People
            }
        };
        match (&mut self.index, changes) {
            (Some(index), Changes::People) => Service::refresh(&self.app, index, settings).await,
            _ => Ok(()),
        }
    }

    /// 人物的平均向量變了之後，存下有改變的建議。
    async fn refresh(app: &App, index: &mut Index, settings: &Settings) -> Result<(), Error> {
        let changed = index.refresh(&app.pool, settings).await?;
        let ids: Vec<i64> = changed.iter().map(|(id, _)| *id).collect();
        let people: Vec<Option<i64>> = changed.iter().map(|(_, new)| new.person).collect();
        let scores: Vec<Option<f64>> = changed.iter().map(|(_, new)| new.score).collect();
        let seconds: Vec<Option<f64>> = changed.iter().map(|(_, new)| new.second).collect();
        // 這段時間裡剛被確認或忽略的臉不動。
        let done: Vec<i64> = sqlx::query_scalar(
            "UPDATE faces_face f SET state = CASE WHEN n.person IS NULL THEN 'unnamed' ELSE 'suggested' END,
                suggested_person_id = n.person, suggested_score = n.score, second_score = n.second
             FROM unnest($1::bigint[], $2::bigint[], $3::float8[], $4::float8[]) AS n (id, person, score, second)
             WHERE f.id = n.id AND f.state IN ('unnamed', 'suggested') RETURNING f.id",
        )
        .bind(&ids)
        .bind(&people)
        .bind(&scores)
        .bind(&seconds)
        .fetch_all(&app.pool)
        .await?;
        let done: HashSet<i64> = done.into_iter().collect();
        for (id, new) in changed.iter().filter(|(id, _)| done.contains(id)) {
            if let Some(face) = index.faces.get_mut(id) {
                face.state = if new.person.is_some() { State::Suggested } else { State::Unnamed };
            }
        }
        Ok(())
    }

    /// 管理頁面要找的「其他照片」。
    async fn answer_jobs(&self, settings: &Settings) -> Result<(), Error> {
        type Job = (i64, i64, Option<f64>);
        let sql = "SELECT id, person_id, threshold FROM faces_facejob WHERE status = 'pending' ORDER BY id LIMIT 10";
        let jobs: Vec<Job> = sqlx::query_as(sql).fetch_all(&self.app.pool).await?;
        let Some(index) = &self.index else { return Ok(()) };
        for (job, person, threshold) in jobs {
            let found = index.similar(person, threshold.unwrap_or(settings.threshold));
            let result: Vec<_> = found.iter().map(|(face, score)| serde_json::json!({ "face": face, "score": score })).collect();
            sqlx::query("UPDATE faces_facejob SET result = $2, status = 'done', finished_at = now() WHERE id = $1")
                .bind(job)
                .bind(Json(result))
                .execute(&self.app.pool)
                .await?;
        }
        Ok(())
    }

    async fn housekeeping(&self) -> sqlx::Result<()> {
        let yesterday = Utc::now() - Span::days(1);
        let seen = self.index.as_ref().map_or(0, |index| index.seen);
        let sql = "DELETE FROM faces_facechange WHERE created_at < $1 AND id <= $2";
        sqlx::query(sql).bind(yesterday).bind(seen).execute(&self.app.pool).await?;
        sqlx::query("DELETE FROM faces_facejob WHERE created_at < $1").bind(yesterday).execute(&self.app.pool).await.map(drop)
    }

    // ---- 圖片 ------------------------------------------------------------------------------

    /// 下一張要看的圖片：先是沒看過的，最新的在前面，再來是該重試的。
    /// 考題的照片不看，印在上面的人不需要命名。
    async fn waiting(&self) -> sqlx::Result<Option<Picture>> {
        let fresh = sqlx::query_as(
            "SELECT i.id, i.document_id, i.format FROM documents_documentimage i JOIN documents_document d ON d.id = i.document_id
             WHERE d.presentation <> 'mistakes' AND NOT EXISTS (SELECT 1 FROM faces_imagefacestate s WHERE s.image_id = i.id)
             ORDER BY i.created_at DESC LIMIT 1",
        )
        .fetch_optional(&self.app.pool)
        .await?;
        if fresh.is_some() {
            return Ok(fresh);
        }
        sqlx::query_as(
            "SELECT i.id, i.document_id, i.format FROM faces_imagefacestate s JOIN documents_documentimage i ON i.id = s.image_id
             WHERE s.status = 'retry' AND s.next_attempt_at <= now() ORDER BY s.next_attempt_at LIMIT 1",
        )
        .fetch_optional(&self.app.pool)
        .await
    }

    /// 看一張圖片。ai 服務沒辦法處理、要晚點再試時回傳 false。
    async fn process(&self, picture: &Picture, settings: &Settings) -> Result<bool, Error> {
        let started = Instant::now();
        let source = images::path_of(&self.app, picture.document_id, picture.id, &picture.format);
        let format = picture.format.clone();
        let (jpeg, scale) = match files::work(move || Ok(pictures::for_ai(&source, &format))).await? {
            Ok(prepared) => prepared,
            Err(error) => {
                let kind = if error.kind() == io::ErrorKind::NotFound { "找不到檔案" } else { "檔案已損壞" };
                self.give_up(picture, settings, &format!("無法讀取圖片：{kind}")).await?;
                return Ok(true);
            }
        };
        match ai::analyze(&self.app, &settings.package, jpeg).await {
            Ok(found) => self.store(picture, &found, scale, settings, started).await?,
            Err(Failure::Unreachable(detail)) => {
                self.report("unreachable", &detail).await?;
                return Ok(false);
            }
            Err(Failure::Refused { code, .. }) if code == "model_missing" => {
                self.report("model_missing", "").await?;
                return Ok(false);
            }
            Err(Failure::Refused { code, detail, .. }) if code == "bad_image" => {
                let problem = if detail.is_empty() { "ai 服務無法讀取這張圖片" } else { &detail };
                self.give_up(picture, settings, problem).await?;
            }
            Err(Failure::Refused { status, code, .. }) => self.retry(picture, settings, &format!("ai 服務回應 {status} {code}")).await?,
        }
        Ok(true)
    }

    async fn store(&self, picture: &Picture, found: &Analysis, scale: f64, settings: &Settings, started: Instant) -> Result<(), Error> {
        let mut db = self.app.pool.begin().await?;
        let sql = "SELECT EXISTS (SELECT 1 FROM documents_documentimage WHERE id = $1)";
        if !sqlx::query_scalar::<_, bool>(sql).bind(picture.id).fetch_one(&mut *db).await? {
            // 處理的時候剛好被刪除了。
            return Ok(());
        }
        // 以前看過的圖片（全部重新處理，或換了模型）：同一個位置的臉沿用原本那一筆，管理員說過的都留著；
        // 沒有人命名的舊臉刪掉，已命名但這次沒有找到的留著。
        let mut old: Vec<Old> = sqlx::query_as(
            "SELECT id, x, y, width, height, state, person_id, ARRAY(SELECT person_id FROM faces_facerejection WHERE face_id = f.id) AS rejected
             FROM faces_face f WHERE image_id = $1 AND NOT manual ORDER BY id FOR UPDATE",
        )
        .bind(picture.id)
        .fetch_all(&mut *db)
        .await?;
        let (mut touched, mut saved) = (Vec::new(), Vec::new());
        for face in &found.faces {
            let size = (face.size * scale).round_ties_even() as i64;
            let is_usable = settings.is_usable(face.score, size, face.blur, face.yaw);
            let mut closest = None;
            for (at, one) in old.iter().enumerate() {
                let overlap = one.overlap(face.place);
                if overlap >= SAME_FACE && closest.is_none_or(|(_, most)| overlap > most) {
                    closest = Some((at, overlap));
                }
            }
            let same = closest.map(|(at, _)| old.remove(at));
            touched.extend(same.as_ref().and_then(|same| same.person_id));
            let is_open = same.as_ref().is_none_or(Old::is_open);
            let new = match &self.index {
                Some(index) if is_open && is_usable => {
                    let rejected = same.iter().flat_map(|same| same.rejected.iter().copied()).collect();
                    index.suggest(&face.embedding, &rejected, settings)
                }
                _ => Suggestion::default(),
            };
            let id: i64 = match &same {
                Some(same) => same.id,
                None => {
                    sqlx::query_scalar(
                        "INSERT INTO faces_face (image_id, x, y, width, height, landmarks, score, size, blur, yaw, usable, embedding,
                            detector, recognizer, manual, state, created_at)
                         VALUES ($1, 0, 0, 0, 0, '[]', 0, 0, 0, 0, false, '', '', '', false, 'unnamed', now()) RETURNING id",
                    )
                    .bind(picture.id)
                    .fetch_one(&mut *db)
                    .await?
                }
            };
            let [x, y, width, height] = face.place;
            sqlx::query(
                "UPDATE faces_face SET x = $2, y = $3, width = $4, height = $5, landmarks = $6, score = $7, size = $8, blur = $9, yaw = $10,
                    usable = $11, embedding = $12, detector = $13, recognizer = $14 WHERE id = $1",
            )
            .bind(id)
            .bind(x)
            .bind(y)
            .bind(width)
            .bind(height)
            .bind(&face.landmarks)
            .bind(face.score)
            .bind(i32::try_from(size).unwrap_or(i32::MAX))
            .bind(face.blur)
            .bind(face.yaw)
            .bind(is_usable)
            .bind(faces::bytes(&face.embedding))
            .bind(&found.detector)
            .bind(&found.recognizer)
            .execute(&mut *db)
            .await?;
            if is_open {
                sqlx::query(
                    "UPDATE faces_face SET state = $2, suggested_person_id = $3, suggested_score = $4, second_score = $5 WHERE id = $1",
                )
                .bind(id)
                .bind(if new.person.is_some() { "suggested" } else { "unnamed" })
                .bind(new.person)
                .bind(new.score)
                .bind(new.second)
                .execute(&mut *db)
                .await?;
            }
            saved.push(id);
        }
        let gone: Vec<i64> = old.iter().filter(|face| face.is_open()).map(|face| face.id).collect();
        for sql in [
            "UPDATE faces_person SET cover_face_id = NULL WHERE cover_face_id = ANY($1)",
            "DELETE FROM faces_facerejection WHERE face_id = ANY($1)",
            "DELETE FROM faces_face WHERE id = ANY($1)",
        ] {
            sqlx::query(sql).bind(&gone).execute(&mut *db).await?;
        }
        saved.extend(gone);
        faces::faces_changed(&mut db, &saved).await?;
        if !touched.is_empty() {
            faces::recompute(&mut db, &touched).await?;
        }
        let took = i32::try_from(started.elapsed().as_millis()).unwrap_or(i32::MAX);
        Service::finish(&mut db, picture, settings, "done", "", Some(took)).await?;
        Ok(db.commit().await?)
    }

    async fn finish(
        db: &mut PgConnection,
        picture: &Picture,
        settings: &Settings,
        status: &str,
        error: &str,
        took: Option<i32>,
    ) -> sqlx::Result<()> {
        // 圖片可能剛好被刪除了，那就不必記。
        sqlx::query(
            "INSERT INTO faces_imagefacestate (image_id, status, package, attempts, error, processed_at, duration_ms)
             SELECT id, $2, $3, 0, $4, now(), $5 FROM documents_documentimage WHERE id = $1
             ON CONFLICT (image_id) DO UPDATE SET status = excluded.status, package = excluded.package, error = excluded.error,
                processed_at = excluded.processed_at, duration_ms = excluded.duration_ms, next_attempt_at = NULL",
        )
        .bind(picture.id)
        .bind(status)
        .bind(&settings.package)
        .bind(short(error))
        .bind(took)
        .execute(db)
        .await
        .map(drop)
    }

    async fn give_up(&self, picture: &Picture, settings: &Settings, error: &str) -> sqlx::Result<()> {
        Service::finish(&mut *self.app.pool.acquire().await?, picture, settings, "failed", error, None).await
    }

    async fn retry(&self, picture: &Picture, settings: &Settings, error: &str) -> sqlx::Result<()> {
        let sql = "SELECT attempts FROM faces_imagefacestate WHERE image_id = $1 AND status = 'retry'";
        let before: Option<i16> = sqlx::query_scalar(sql).bind(picture.id).fetch_optional(&self.app.pool).await?;
        let attempts = before.unwrap_or(0) + 1;
        let Some(minutes) = RETRIES.get(attempts as usize - 1) else {
            let sql =
                "UPDATE faces_imagefacestate SET status = 'failed', attempts = $2, error = $3, next_attempt_at = NULL WHERE image_id = $1";
            return sqlx::query(sql).bind(picture.id).bind(attempts).bind(short(error)).execute(&self.app.pool).await.map(drop);
        };
        sqlx::query(
            "INSERT INTO faces_imagefacestate (image_id, status, package, attempts, error, next_attempt_at, processed_at)
             SELECT id, 'retry', $2, $3, $4, $5, now() FROM documents_documentimage WHERE id = $1
             ON CONFLICT (image_id) DO UPDATE SET status = excluded.status, package = excluded.package, attempts = excluded.attempts,
                error = excluded.error, next_attempt_at = excluded.next_attempt_at, processed_at = excluded.processed_at",
        )
        .bind(picture.id)
        .bind(&settings.package)
        .bind(attempts)
        .bind(short(error))
        .bind(Utc::now() + Span::minutes(*minutes))
        .execute(&self.app.pool)
        .await
        .map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlaps() {
        let old = Old { id: 1, x: 0.1, y: 0.1, width: 0.2, height: 0.2, state: "unnamed".into(), person_id: None, rejected: vec![] };
        assert!((old.overlap([0.1, 0.1, 0.2, 0.2]) - 1.0).abs() < 1e-9);
        assert!((old.overlap([0.2, 0.1, 0.2, 0.2]) - 1.0 / 3.0).abs() < 1e-9);
        assert_eq!(old.overlap([0.5, 0.5, 0.2, 0.2]), 0.0);
    }
}
