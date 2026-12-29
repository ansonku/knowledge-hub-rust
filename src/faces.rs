//! 人臉辨識的設定，以及管理員對臉和人物做的事。對應 faces/operations.py、changes.py、packages.py 與 models.py。
//!
//! 計算由 km 的 ai 服務做，結果存在資料表。每次改動都記進 faces_facechange，faces 服務照著更新記憶體裡的向量；
//! 相關人物的平均向量（已確認的臉的平均）也一起重算。

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::{FromRow, PgConnection, PgPool};
use uuid::Uuid;

use crate::{
    text::is_space,
    users::audit,
    web::{self, Error},
};

/// 夠清楚的臉才自動比對。
pub const MIN_SCORE: f64 = 0.6;
pub const MIN_BLUR: f64 = 25.0;
pub const MAX_YAW: f64 = 45.0;
const MOST_NAME: usize = 60;

/// ai 服務提供的一組模型。
pub struct Package {
    pub detector: &'static str,
    pub recognizer: &'static str,
    pub size: i64,
}

pub fn package(name: &str) -> Option<Package> {
    (name == "buffalo_l").then_some(Package { detector: "buffalo_l/det_10g", recognizer: "buffalo_l/w600k_r50", size: 288_621_354 })
}

pub fn recognizer(name: &str) -> &'static str {
    package(name).map_or("", |package| package.recognizer)
}

#[derive(FromRow, Clone)]
pub struct Settings {
    pub enabled: bool,
    pub package: String,
    pub threshold: f64,
    pub margin: f64,
    pub min_size: i16,
    pub paused: bool,
}

impl Settings {
    /// 只有一筆；還沒有時用預設值建立。
    pub async fn current(db: &mut PgConnection) -> sqlx::Result<Settings> {
        sqlx::query(
            "INSERT INTO faces_facesettings (id, enabled, package, threshold, margin, min_size, paused)
             SELECT 1, false, 'buffalo_l', 0.5, 0.05, 50, false WHERE NOT EXISTS (SELECT 1 FROM faces_facesettings WHERE id = 1)
             ON CONFLICT (id) DO NOTHING",
        )
        .execute(&mut *db)
        .await?;
        sqlx::query_as("SELECT * FROM faces_facesettings WHERE id = 1").fetch_one(db).await
    }

    pub async fn read(pool: &PgPool) -> sqlx::Result<Settings> {
        Settings::current(&mut *pool.acquire().await?).await
    }

    pub fn is_usable(&self, score: f64, size: i64, blur: f64, yaw: f64) -> bool {
        score >= MIN_SCORE && size >= i64::from(self.min_size) && blur >= MIN_BLUR && yaw.abs() <= MAX_YAW
    }
}

/// faces 服務最後一次回報的狀態。
#[derive(FromRow)]
pub struct Reported {
    pub seen_at: Option<DateTime<Utc>>,
    pub ai_state: String,
    pub ai_detail: String,
    pub ai_memory_bytes: Option<i64>,
    pub ai_loaded: bool,
}

impl Reported {
    pub async fn current(db: &mut PgConnection) -> sqlx::Result<Reported> {
        sqlx::query(
            "INSERT INTO faces_faceservicestate (id, ai_state, ai_detail, ai_loaded)
             SELECT 1, '', '', false WHERE NOT EXISTS (SELECT 1 FROM faces_faceservicestate WHERE id = 1) ON CONFLICT (id) DO NOTHING",
        )
        .execute(&mut *db)
        .await?;
        sqlx::query_as("SELECT * FROM faces_faceservicestate WHERE id = 1").fetch_one(db).await
    }
}

// ---- 向量 ----------------------------------------------------------------------------------

/// 資料庫裡是 512 個 little-endian 的 float32。
pub fn vector(bytes: &[u8]) -> Vec<f32> {
    bytes.as_chunks().0.iter().map(|part| f32::from_le_bytes(*part)).collect()
}

pub fn bytes(vector: &[f32]) -> Vec<u8> {
    vector.iter().flat_map(|number| number.to_le_bytes()).collect()
}

/// 內積；向量的長度都是 1，所以就是相似度。分成 16 條同時加，編譯器才能用向量指令。
pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut lanes = [0f32; 16];
    let ((left, left_rest), (right, right_rest)) = (a.as_chunks::<16>(), b.as_chunks::<16>());
    let rest: f32 = left_rest.iter().zip(right_rest).map(|(x, y)| x * y).sum();
    for (x, y) in left.iter().zip(right) {
        for at in 0..16 {
            lanes[at] += x[at] * y[at];
        }
    }
    lanes.iter().sum::<f32>() + rest
}

/// 幾個向量的平均，再縮放成長度 1。
fn unit_mean(vectors: &[Vec<f32>]) -> Option<Vec<f32>> {
    let mut mean = vec![0f32; vectors.first()?.len()];
    for vector in vectors {
        mean.iter_mut().zip(vector).for_each(|(sum, number)| *sum += number);
    }
    mean.iter_mut().for_each(|sum| *sum /= vectors.len() as f32);
    let norm = dot(&mean, &mean).sqrt();
    (norm > 1e-9).then(|| mean.iter().map(|number| number / norm).collect())
}

// ---- 要 faces 服務重新讀取的東西 ------------------------------------------------------------

pub async fn faces_changed(db: &mut PgConnection, faces: &[i64]) -> sqlx::Result<()> {
    let sql = "INSERT INTO faces_facechange (kind, face_id, created_at) SELECT 'face', id, now() FROM (SELECT DISTINCT unnest($1::bigint[]) AS id) ids";
    sqlx::query(sql).bind(faces).execute(db).await.map(drop)
}

async fn people_changed(db: &mut PgConnection, people: &[i64]) -> sqlx::Result<()> {
    let sql = "INSERT INTO faces_facechange (kind, person_id, created_at) SELECT 'person', id, now() FROM (SELECT DISTINCT unnest($1::bigint[]) AS id) ids";
    sqlx::query(sql).bind(people).execute(db).await.map(drop)
}

/// 全部重新載入。
pub async fn reset(db: &mut PgConnection) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO faces_facechange (kind, created_at) VALUES ('reset', clock_timestamp())").execute(db).await.map(drop)
}

// ---- 操作 ----------------------------------------------------------------------------------

fn refuse<T>(problem: impl Into<String>) -> Result<T, Error> {
    Err(Error::Invalid(json!({ "detail": problem.into() })))
}

#[derive(FromRow, Clone)]
pub struct Person {
    pub id: i64,
    pub name: String,
    pub hidden: bool,
    pub cover_face_id: Option<i64>,
    pub confirmed_count: i32,
}

impl Person {
    pub async fn find(db: &mut PgConnection, id: Option<i64>) -> Result<Person, Error> {
        let sql = "SELECT id, name, hidden, cover_face_id, confirmed_count FROM faces_person WHERE id = $1";
        sqlx::query_as(sql).bind(id).fetch_optional(db).await?.ok_or(Error::Missing("Person"))
    }

    pub fn brief(&self) -> Value {
        json!({ "id": self.id, "name": self.name })
    }
}

fn clean_name(name: &str) -> Result<String, Error> {
    let name = name.split(is_space).filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        return refuse("請輸入名字。");
    }
    if name.chars().count() > MOST_NAME {
        return refuse(format!("名字最多 {MOST_NAME} 個字。"));
    }
    Ok(name)
}

/// 用目前的模型做出來的、已確認的臉，重算這些人的平均向量。
pub async fn recompute(db: &mut PgConnection, people: &[i64]) -> sqlx::Result<()> {
    let recognizer = recognizer(&Settings::current(db).await?.package);
    let found: Vec<i64> =
        sqlx::query_scalar("SELECT id FROM faces_person WHERE id = ANY($1) ORDER BY id").bind(people).fetch_all(&mut *db).await?;
    for person in found {
        let rows: Vec<Vec<u8>> = sqlx::query_scalar(
            "SELECT embedding FROM faces_face WHERE person_id = $1 AND state = 'confirmed' AND recognizer = $2 AND NOT manual ORDER BY id",
        )
        .bind(person)
        .bind(recognizer)
        .fetch_all(&mut *db)
        .await?;
        let centroid = unit_mean(&rows.iter().map(|row| vector(row)).collect::<Vec<_>>());
        sqlx::query(
            "UPDATE faces_person p SET centroid = $2, centroid_model = $3, updated_at = clock_timestamp(),
                confirmed_count = (SELECT count(*) FROM faces_face WHERE person_id = p.id AND state = 'confirmed'),
                cover_face_id = (SELECT id FROM faces_face WHERE id = p.cover_face_id AND person_id = p.id AND state = 'confirmed')
             WHERE id = $1",
        )
        .bind(person)
        .bind(centroid.as_deref().map(bytes))
        .bind(if centroid.is_some() { recognizer } else { "" })
        .execute(&mut *db)
        .await?;
    }
    people_changed(db, people).await
}

/// 鎖住這些臉，回傳它們現在是誰。
async fn lock(db: &mut PgConnection, faces: &[i64]) -> Result<Vec<i64>, Error> {
    let sql = "SELECT id, person_id FROM faces_face WHERE id = ANY($1) ORDER BY id FOR UPDATE";
    let rows: Vec<(i64, Option<i64>)> = sqlx::query_as(sql).bind(faces).fetch_all(db).await?;
    if faces.iter().any(|face| !rows.iter().any(|(id, _)| id == face)) {
        return refuse("有些臉已經不存在，請重新整理。");
    }
    Ok(rows.into_iter().filter_map(|(_, person)| person).collect())
}

/// 這些臉就是這個人。
pub async fn confirm(db: &mut PgConnection, actor: Uuid, faces: &[i64], person: &Person) -> Result<(), Error> {
    let mut touched = lock(db, faces).await?;
    touched.push(person.id);
    sqlx::query(
        "UPDATE faces_face SET state = 'confirmed', person_id = $2, suggested_person_id = NULL, suggested_score = NULL, second_score = NULL,
            confirmed_by_id = $3, confirmed_at = now() WHERE id = ANY($1)",
    )
    .bind(faces)
    .bind(person.id)
    .bind(actor)
    .execute(&mut *db)
    .await?;
    let sql = "DELETE FROM faces_facerejection WHERE face_id = ANY($1) AND person_id = $2";
    sqlx::query(sql).bind(faces).bind(person.id).execute(&mut *db).await?;
    faces_changed(db, faces).await?;
    recompute(db, &touched).await?;
    if person.cover_face_id.is_none() {
        // 還沒有選封面時，用最清楚的一張。
        sqlx::query(
            "UPDATE faces_person SET cover_face_id = (SELECT id FROM faces_face WHERE person_id = $1 AND state = 'confirmed'
                ORDER BY usable DESC, size DESC, blur DESC LIMIT 1) WHERE id = $1",
        )
        .bind(person.id)
        .execute(db)
        .await?;
    }
    Ok(())
}

/// 這些臉是叫這個名字的人；還沒有這個人就建立。
pub async fn name(db: &mut PgConnection, actor: Uuid, faces: &[i64], text: &str) -> Result<Person, Error> {
    let name = clean_name(text)?;
    let made: Option<i64> = sqlx::query_scalar(
        "INSERT INTO faces_person (name, hidden, centroid_model, confirmed_count, created_at, updated_at, created_by_id)
         SELECT $1, false, '', 0, now(), now(), $2 WHERE NOT EXISTS (SELECT 1 FROM faces_person WHERE name = $1)
         ON CONFLICT (name) DO NOTHING RETURNING id",
    )
    .bind(&name)
    .bind(actor)
    .fetch_optional(&mut *db)
    .await?;
    let id: i64 = match made {
        Some(id) => id,
        None => sqlx::query_scalar("SELECT id FROM faces_person WHERE name = $1").bind(&name).fetch_one(&mut *db).await?,
    };
    let person = Person::find(db, Some(id)).await?;
    if made.is_some() {
        audit(db, "face_person_created", actor, Some(actor), json!({ "person": id, "name": name })).await?;
    }
    confirm(db, actor, faces, &person).await?;
    Ok(person)
}

/// 這些臉不是這個人：不再建議，原本確認過的也收回。
pub async fn reject(db: &mut PgConnection, faces: &[i64], person: &Person) -> Result<(), Error> {
    lock(db, faces).await?;
    sqlx::query(
        "INSERT INTO faces_facerejection (face_id, person_id, created_at)
         SELECT DISTINCT id, $2::bigint, now() FROM unnest($1::bigint[]) id ON CONFLICT DO NOTHING",
    )
    .bind(faces)
    .bind(person.id)
    .execute(&mut *db)
    .await?;
    sqlx::query(
        "UPDATE faces_face SET state = 'unnamed', person_id = NULL, suggested_person_id = NULL, suggested_score = NULL, second_score = NULL,
            confirmed_by_id = NULL, confirmed_at = NULL WHERE id = ANY($1) AND (person_id = $2 OR suggested_person_id = $2)",
    )
    .bind(faces)
    .bind(person.id)
    .execute(&mut *db)
    .await?;
    faces_changed(db, faces).await?;
    Ok(recompute(db, &[person.id]).await?)
}

/// 移出：回到未命名。
pub async fn unassign(db: &mut PgConnection, faces: &[i64]) -> Result<(), Error> {
    let touched = lock(db, faces).await?;
    let sql = "UPDATE faces_face SET state = 'unnamed', person_id = NULL, confirmed_by_id = NULL, confirmed_at = NULL WHERE id = ANY($1)";
    sqlx::query(sql).bind(faces).execute(&mut *db).await?;
    faces_changed(db, faces).await?;
    Ok(recompute(db, &touched).await?)
}

/// 忽略陌生人或不值得命名的臉，之後不再比對；也可以取消忽略。
pub async fn ignore(db: &mut PgConnection, faces: &[i64], ignored: bool) -> Result<(), Error> {
    let touched = lock(db, faces).await?;
    let sql = if ignored {
        "UPDATE faces_face SET state = 'ignored', person_id = NULL, suggested_person_id = NULL, suggested_score = NULL, second_score = NULL,
            confirmed_by_id = NULL, confirmed_at = NULL WHERE id = ANY($1)"
    } else {
        "UPDATE faces_face SET state = 'unnamed' WHERE id = ANY($1) AND state = 'ignored'"
    };
    sqlx::query(sql).bind(faces).execute(&mut *db).await?;
    faces_changed(db, faces).await?;
    Ok(recompute(db, &touched).await?)
}

pub async fn rename(db: &mut PgConnection, actor: Uuid, person: &Person, text: &str) -> Result<(), Error> {
    let name = clean_name(text)?;
    let sql = "SELECT EXISTS (SELECT 1 FROM faces_person WHERE name = $1 AND id <> $2)";
    if sqlx::query_scalar(sql).bind(&name).bind(person.id).fetch_one(&mut *db).await? {
        return refuse("已經有人叫這個名字；要把兩個人合在一起，請用「合併到…」。");
    }
    let sql = "UPDATE faces_person SET name = $2, updated_at = now() WHERE id = $1";
    sqlx::query(sql).bind(person.id).bind(&name).execute(&mut *db).await?;
    Ok(audit(db, "face_person_renamed", actor, Some(actor), json!({ "person": person.id, "old": person.name, "name": name })).await?)
}

pub async fn hide(db: &mut PgConnection, person: i64, hidden: bool) -> sqlx::Result<()> {
    sqlx::query("UPDATE faces_person SET hidden = $2, updated_at = now() WHERE id = $1")
        .bind(person)
        .bind(hidden)
        .execute(db)
        .await
        .map(drop)
}

pub async fn set_cover(db: &mut PgConnection, person: i64, face: i64) -> Result<(), Error> {
    let sql = "SELECT coalesce(person_id = $2 AND state = 'confirmed', false) FROM faces_face WHERE id = $1";
    let fits: Option<bool> = sqlx::query_scalar(sql).bind(face).bind(person).fetch_optional(&mut *db).await?;
    if !fits.ok_or(Error::Missing("Face"))? {
        return refuse("只能選這個人已確認的臉。");
    }
    let sql = "UPDATE faces_person SET cover_face_id = $2, updated_at = now() WHERE id = $1";
    sqlx::query(sql).bind(person).bind(face).execute(db).await?;
    Ok(())
}

/// 刪除人物這一筆；屬於他的臉要先處理好。
async fn remove_person(db: &mut PgConnection, person: i64) -> sqlx::Result<()> {
    for sql in [
        "DELETE FROM faces_facerejection WHERE person_id = $1",
        "DELETE FROM faces_facejob WHERE person_id = $1",
        "DELETE FROM faces_person WHERE id = $1",
    ] {
        sqlx::query(sql).bind(person).execute(&mut *db).await?;
    }
    people_changed(db, &[person]).await
}

/// 建議是這個人的臉回到未命名。
async fn drop_suggestions(db: &mut PgConnection, person: i64) -> sqlx::Result<Vec<i64>> {
    let sql = "UPDATE faces_face SET state = 'unnamed', suggested_person_id = NULL, suggested_score = NULL, second_score = NULL
               WHERE suggested_person_id = $1 RETURNING id";
    sqlx::query_scalar(sql).bind(person).fetch_all(db).await
}

/// `source` 的一切都變成 `target` 的，然後 `source` 消失。
pub async fn merge(db: &mut PgConnection, actor: Uuid, source: &Person, target: &Person) -> Result<(), Error> {
    if source.id == target.id {
        return refuse("不能合併到同一個人。");
    }
    let sql = "UPDATE faces_face SET person_id = $2 WHERE person_id = $1 RETURNING id";
    let mut faces: Vec<i64> = sqlx::query_scalar(sql).bind(source.id).bind(target.id).fetch_all(&mut *db).await?;
    faces.extend(drop_suggestions(db, source.id).await?);
    sqlx::query(
        "INSERT INTO faces_facerejection (face_id, person_id, created_at)
         SELECT face_id, $2, clock_timestamp() FROM faces_facerejection WHERE person_id = $1 ON CONFLICT DO NOTHING",
    )
    .bind(source.id)
    .bind(target.id)
    .execute(&mut *db)
    .await?;
    let about = json!({ "merged": source.id, "merged_name": source.name, "person": target.id, "name": target.name });
    audit(db, "face_people_merged", actor, Some(actor), about).await?;
    remove_person(db, source.id).await?;
    faces_changed(db, &faces).await?;
    Ok(recompute(db, &[target.id]).await?)
}

/// 刪除人物；他的臉回到未命名。
pub async fn delete_person(db: &mut PgConnection, actor: Uuid, person: &Person) -> sqlx::Result<()> {
    let sql = "UPDATE faces_face SET state = 'unnamed', person_id = NULL, confirmed_by_id = NULL, confirmed_at = NULL WHERE person_id = $1 RETURNING id";
    let mut faces: Vec<i64> = sqlx::query_scalar(sql).bind(person.id).fetch_all(&mut *db).await?;
    faces.extend(drop_suggestions(db, person.id).await?);
    let about = json!({ "person": person.id, "name": person.name, "faces": faces.len() });
    audit(db, "face_person_deleted", actor, Some(actor), about).await?;
    remove_person(db, person.id).await?;
    faces_changed(db, &faces).await
}

/// 刪除所有的臉、向量和人物，並關閉人臉辨識。圖片都留著。
pub async fn delete_all(db: &mut PgConnection, actor: Uuid) -> sqlx::Result<()> {
    let counts = "SELECT (SELECT count(*) FROM faces_face), (SELECT count(*) FROM faces_person)";
    let (faces, people): (i64, i64) = sqlx::query_as(counts).fetch_one(&mut *db).await?;
    for sql in [
        "UPDATE faces_person SET cover_face_id = NULL",
        "DELETE FROM faces_facejob",
        "DELETE FROM faces_facerejection",
        "DELETE FROM faces_face",
        "DELETE FROM faces_person",
        "DELETE FROM faces_imagefacestate",
        "DELETE FROM faces_facechange",
        "UPDATE faces_faceservicestate SET ai_state = 'disabled' WHERE id = 1",
    ] {
        sqlx::query(sql).execute(&mut *db).await?;
    }
    reset(db).await?;
    Settings::current(db).await?;
    let sql = "UPDATE faces_facesettings SET enabled = false, updated_at = now(), updated_by_id = $1 WHERE id = 1";
    sqlx::query(sql).bind(actor).execute(&mut *db).await?;
    audit(db, "face_data_deleted", actor, Some(actor), json!({ "faces": faces, "people": people })).await
}

/// 資料庫的時間，或是 null。
pub fn moment(at: Option<DateTime<Utc>>) -> Value {
    at.map_or(Value::Null, |at| json!(web::time(at)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vectors() {
        let one: Vec<f32> = (0..20).map(|n| if n == 3 { 1.0 } else { 0.0 }).collect();
        let other: Vec<f32> = (0..20).map(|n| if n == 17 { 1.0 } else { 0.0 }).collect();
        assert_eq!(vector(&bytes(&one)), one);
        assert_eq!((dot(&one, &one), dot(&one, &other), dot(&other, &other)), (1.0, 0.0, 1.0));
        let mean = unit_mean(&[one.clone(), other]).unwrap();
        assert!((dot(&mean, &mean) - 1.0).abs() < 1e-6 && (dot(&mean, &one) - 0.5f32.sqrt()).abs() < 1e-6);
        let opposite: Vec<f32> = one.iter().map(|number| -number).collect();
        assert!(unit_mean(&[one, opposite]).is_none() && unit_mean(&[]).is_none());
    }

    #[test]
    fn names() {
        assert_eq!(clean_name("  王\u{3000} 小明 ").ok().unwrap(), "王 小明");
        assert!(clean_name(" \n").is_err() && clean_name(&"字".repeat(61)).is_err() && clean_name(&"字".repeat(60)).is_ok());
    }
}
