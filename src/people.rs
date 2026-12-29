//! 「人物」頁面。對應 faces/people_api.py，只給管理員，也不會公開。垃圾桶裡的文件的圖片都不算。

use axum::{
    extract::{Path, Request, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, FromRow, PgPool, types::Json};
use uuid::Uuid;

use crate::{
    App,
    faces::{self, MAX_YAW, MIN_BLUR, MIN_SCORE, Person, Settings, moment},
    images,
    input::{Input, Text, number_of, one},
    visit::Visit,
    web::{self, Answer, Error, Query},
};

const PAGE: i64 = 60;
const MOST_PAGE: i64 = 200;
const MOST_OFFSET: i64 = 1_000_000_000;
const FACE_SIDE: u32 = 160;
/// 臉的四周也留一些，看得到頭髮和下巴。
const FACE_MARGIN: f64 = 1.6;

fn refuse<T>(problem: &str) -> Result<T, Error> {
    Err(Error::Invalid(json!({ "detail": problem })))
}

/// 網址裡的編號；太大的就是找不到。
fn number(text: &str) -> Option<i64> {
    text.parse().ok()
}

/// 查詢參數裡的整數；Python 的 int() 不收小數點。太大的當成最大值。
fn whole(text: &str) -> Option<i64> {
    let text = text.trim();
    if text.contains('.') {
        return None;
    }
    number_of(&json!(text)).or_else(|| {
        let digits = text.trim_start_matches(['+', '-']);
        let is_number = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
        is_number.then_some(if text.starts_with('-') { i64::MIN } else { i64::MAX })
    })
}

fn number_list(text: &str) -> Result<Vec<i64>, Error> {
    let found: Option<Vec<i64>> = text.split(',').filter(|part| !part.trim().is_empty()).map(whole).collect();
    let Some(mut found) = found else { return refuse("人物的編號不正確。") };
    found.truncate(10);
    Ok(found)
}

fn page(query: &Query) -> Result<(i64, i64), Error> {
    let read = |name: &str, usual: i64| query.get(name).map_or(Some(usual), whole);
    match (read("offset", 0), read("limit", PAGE)) {
        (Some(offset), Some(limit)) => Ok((offset.clamp(0, MOST_OFFSET), limit.clamp(1, MOST_PAGE))),
        _ => refuse("分頁參數不正確。"),
    }
}

// ---- 一張臉 --------------------------------------------------------------------------------

#[derive(FromRow)]
struct Face {
    id: i64,
    image_id: Uuid,
    document_id: Uuid,
    title: String,
    state: String,
    usable: bool,
    manual: bool,
    size: i32,
    blur: f64,
    yaw: f64,
    score: f64,
    person_id: Option<i64>,
    person: Option<String>,
    suggested_person_id: Option<i64>,
    suggested: Option<String>,
    suggested_score: Option<f64>,
    second_score: Option<f64>,
}

const FACES: &str = "FROM faces_face f JOIN documents_documentimage i ON i.id = f.image_id
    JOIN documents_document d ON d.id = i.document_id AND NOT d.is_trashed
    LEFT JOIN faces_person p ON p.id = f.person_id LEFT JOIN faces_person s ON s.id = f.suggested_person_id";
const FACE: &str = "f.id, f.image_id, i.document_id, d.title, f.state, f.usable, f.manual, f.size, f.blur, f.yaw, f.score, f.person_id,
    p.name AS person, f.suggested_person_id, s.name AS suggested, f.suggested_score, f.second_score";

impl Face {
    /// 為什麼不自動比對。
    fn reason(&self, settings: &Settings) -> &'static str {
        if self.usable {
            ""
        } else if self.manual {
            "手動框選"
        } else if self.size < i32::from(settings.min_size) {
            "太小"
        } else if self.blur < MIN_BLUR {
            "太模糊"
        } else if self.yaw.abs() > MAX_YAW {
            "側臉"
        } else if self.score < MIN_SCORE {
            "不確定是臉"
        } else {
            "不清楚"
        }
    }

    fn payload(&self, settings: &Settings, score: Option<f64>) -> Value {
        let brief = |id: Option<i64>, name: &Option<String>| id.map(|id| json!({ "id": id, "name": name }));
        json!({
            "id": self.id, "image": self.image_id, "document": self.document_id, "title": self.title, "state": self.state,
            "usable": self.usable, "reason": self.reason(settings), "person": brief(self.person_id, &self.person),
            "suggested": brief(self.suggested_person_id, &self.suggested), "score": score.or(self.suggested_score),
            "second_score": self.second_score,
        })
    }
}

/// 一頁符合條件的臉，和全部有幾張。條件裡的 $1 是人物。
async fn faces_page(
    pool: &PgPool,
    which: &'static str,
    order: &'static str,
    person: Option<i64>,
    (offset, limit): (i64, i64),
) -> sqlx::Result<(i64, Vec<Face>)> {
    let count = format!("SELECT count(*) {FACES} WHERE ($1::bigint IS NULL OR true) AND {which}");
    let total = sqlx::query_scalar(AssertSqlSafe(count)).bind(person).fetch_one(pool).await?;
    let sql = format!("SELECT {FACE} {FACES} WHERE ($1::bigint IS NULL OR true) AND {which} ORDER BY {order} OFFSET $2 LIMIT $3");
    let rows = sqlx::query_as(AssertSqlSafe(sql)).bind(person).bind(offset).bind(limit).fetch_all(pool).await?;
    Ok((total, rows))
}

// ---- 總覽 ----------------------------------------------------------------------------------

async fn summary(pool: &PgPool) -> sqlx::Result<Value> {
    let settings = Settings::read(pool).await?;
    let (has_data, pending, unnamed): (bool, i64, i64) = sqlx::query_as(
        "SELECT EXISTS (SELECT 1 FROM faces_person) OR EXISTS (SELECT 1 FROM faces_face),
            count(*) FILTER (WHERE f.state = 'suggested' AND NOT s.hidden), count(*) FILTER (WHERE f.state = 'unnamed')
         FROM faces_face f JOIN documents_documentimage i ON i.id = f.image_id
         JOIN documents_document d ON d.id = i.document_id AND NOT d.is_trashed LEFT JOIN faces_person s ON s.id = f.suggested_person_id",
    )
    .fetch_one(pool)
    .await?;
    Ok(json!({ "enabled": settings.enabled, "has_data": has_data, "pending": pending, "unnamed": unnamed }))
}

pub async fn status(State(app): State<App>) -> Answer {
    web::ok(summary(&app.pool).await?)
}

pub async fn list(State(app): State<App>, visit: Visit) -> Answer {
    type Row = (i64, String, bool, Option<i64>, i64, i64);
    let rows: Vec<Row> = sqlx::query_as(
        "WITH seen AS (SELECT f.image_id, f.person_id, f.suggested_person_id, f.state FROM faces_face f
            JOIN documents_documentimage i ON i.id = f.image_id JOIN documents_document d ON d.id = i.document_id AND NOT d.is_trashed),
         photos AS (SELECT person_id, count(DISTINCT image_id) AS count FROM seen WHERE state = 'confirmed' GROUP BY person_id),
         pending AS (SELECT suggested_person_id, count(*) AS count FROM seen WHERE state = 'suggested' GROUP BY suggested_person_id)
         SELECT p.id, p.name, p.hidden, p.cover_face_id, coalesce(photos.count, 0), coalesce(pending.count, 0)
         FROM faces_person p LEFT JOIN photos ON photos.person_id = p.id LEFT JOIN pending ON pending.suggested_person_id = p.id
         WHERE $1 OR NOT p.hidden ORDER BY 5 DESC, p.name",
    )
    .bind(visit.query().get("hidden") == Some("1"))
    .fetch_all(&app.pool)
    .await?;
    let people = rows.into_iter().map(|(id, name, hidden, cover, photos, pending)| {
        json!({ "id": id, "name": name, "hidden": hidden, "photos": photos, "pending": pending, "cover": cover })
    });
    let mut body = summary(&app.pool).await?;
    body["people"] = people.collect();
    web::ok(body)
}

/// 還沒有人命名的臉，最清楚的在前面。
pub async fn unnamed(State(app): State<App>, visit: Visit) -> Answer {
    let page = page(&visit.query())?;
    let settings = Settings::read(&app.pool).await?;
    let order = "f.usable DESC, f.size DESC, f.id DESC";
    let (total, rows) = faces_page(&app.pool, "f.state = 'unnamed'", order, None, page).await?;
    web::ok(json!({ "total": total, "faces": rows.iter().map(|face| face.payload(&settings, None)).collect::<Vec<_>>() }))
}

// ---- 照片 ----------------------------------------------------------------------------------

#[derive(FromRow)]
struct Photo {
    id: Uuid,
    document_id: Uuid,
    title: String,
    width: i32,
    height: i32,
    taken_at: Option<DateTime<Utc>>,
    uploaded_at: DateTime<Utc>,
}

impl Photo {
    fn payload(&self) -> Value {
        json!({
            "image": self.id, "document": self.document_id, "title": self.title, "width": self.width, "height": self.height,
            "date": web::time(self.taken_at.unwrap_or(self.uploaded_at)), "taken": self.taken_at.is_some(),
        })
    }
}

/// 同時有這些人（$1）的照片。
const PHOTOS: &str = "FROM documents_documentimage i JOIN documents_document d ON d.id = i.document_id AND NOT d.is_trashed
    WHERE i.id IN (SELECT image_id FROM faces_face WHERE person_id = ($1::bigint[])[1] AND state = 'confirmed')
        AND NOT EXISTS (SELECT 1 FROM unnest($1::bigint[]) person WHERE NOT EXISTS
            (SELECT 1 FROM faces_face f WHERE f.image_id = i.id AND f.person_id = person AND f.state = 'confirmed'))";

/// 一頁照片，新的在前面，和全部有幾張。
async fn photos_page(pool: &PgPool, people: &[i64], (offset, limit): (i64, i64)) -> sqlx::Result<(i64, Vec<Value>)> {
    let count = format!("SELECT count(*) {PHOTOS}");
    let total = sqlx::query_scalar(AssertSqlSafe(count)).bind(people).fetch_one(pool).await?;
    let sql = format!(
        "SELECT i.id, i.document_id, d.title, i.width, i.height, i.taken_at, i.uploaded_at {PHOTOS}
         ORDER BY coalesce(i.taken_at, i.uploaded_at) DESC, i.id OFFSET $2 LIMIT $3"
    );
    let rows: Vec<Photo> = sqlx::query_as(AssertSqlSafe(sql)).bind(people).bind(offset).bind(limit).fetch_all(pool).await?;
    Ok((total, rows.iter().map(Photo::payload).collect()))
}

/// 一起出現的照片。
pub async fn together(State(app): State<App>, visit: Visit) -> Answer {
    let query = visit.query();
    let people = number_list(query.text("people"))?;
    if people.len() < 2 {
        return refuse("至少選兩個人。");
    }
    let (total, photos) = photos_page(&app.pool, &people, page(&query)?).await?;
    web::ok(json!({ "total": total, "photos": photos }))
}

// ---- 一個人 --------------------------------------------------------------------------------

async fn find(app: &App, id: &str) -> Result<Person, Error> {
    Person::find(&mut *app.pool.acquire().await?, number(id)).await
}

async fn detail(app: &App, id: i64) -> Answer {
    let person = Person::find(&mut *app.pool.acquire().await?, Some(id)).await?;
    let (confirmed, pending): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE f.state = 'confirmed' AND f.person_id = $1),
            count(*) FILTER (WHERE f.state = 'suggested' AND f.suggested_person_id = $1)
         FROM faces_face f JOIN documents_documentimage i ON i.id = f.image_id JOIN documents_document d ON d.id = i.document_id
         WHERE NOT d.is_trashed AND (f.person_id = $1 OR f.suggested_person_id = $1)",
    )
    .bind(id)
    .fetch_one(&app.pool)
    .await?;
    let sql = format!("SELECT count(*), count(DISTINCT i.document_id), min(coalesce(i.taken_at, i.uploaded_at)) {PHOTOS}");
    let (photos, albums, since): (i64, i64, Option<DateTime<Utc>>) =
        sqlx::query_as(AssertSqlSafe(sql)).bind([id]).fetch_one(&app.pool).await?;
    web::ok(json!({
        "id": id, "name": person.name, "hidden": person.hidden, "cover": person.cover_face_id, "confirmed": confirmed,
        "photos": photos, "albums": albums, "pending": pending, "since": moment(since),
    }))
}

pub async fn show(State(app): State<App>, Path(id): Path<String>) -> Answer {
    detail(&app, find(&app, &id).await?.id).await
}

pub async fn update(State(app): State<App>, visit: Visit, Path(id): Path<String>, request: Request) -> Answer {
    let user = visit.member()?;
    let person = find(&app, &id).await?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let name = fields.text("name", Text { most: 200, ..Text::optional() });
    let hidden = fields.flag("hidden", false);
    let cover = if fields.has("cover") { fields.number("cover", None, false) } else { None };
    fields.done()?;
    // 和 Django 版相同，三項各自完成；後面的失敗不影響前面的。
    if let Some(name) = name {
        let mut db = app.pool.begin().await?;
        faces::rename(&mut db, user.id, &person, &name).await?;
        db.commit().await?;
    }
    let mut db = app.pool.acquire().await?;
    if let Some(hidden) = hidden {
        faces::hide(&mut db, person.id, hidden).await?;
    }
    if let Some(cover) = cover {
        faces::set_cover(&mut db, person.id, cover).await?;
    }
    drop(db);
    detail(&app, person.id).await
}

pub async fn delete(State(app): State<App>, visit: Visit, Path(id): Path<String>) -> Answer {
    let user = visit.member()?;
    let person = find(&app, &id).await?;
    let mut db = app.pool.begin().await?;
    faces::delete_person(&mut db, user.id, &person).await?;
    db.commit().await?;
    Ok(web::empty(StatusCode::NO_CONTENT))
}

pub async fn merge(State(app): State<App>, visit: Visit, Path(id): Path<String>, request: Request) -> Answer {
    let user = visit.member()?;
    let source = find(&app, &id).await?;
    let input = Input::read(&app, request).await?;
    let mut db = app.pool.begin().await?;
    let target = Person::find(&mut db, input.raw("into").and_then(number_of)).await?;
    faces::merge(&mut db, user.id, &source, &target).await?;
    db.commit().await?;
    detail(&app, target.id).await
}

/// 這個人的照片；`with` 是同時也要有的其他人。
pub async fn photos(State(app): State<App>, visit: Visit, Path(id): Path<String>) -> Answer {
    const COMPANY: i64 = 20;
    let person = find(&app, &id).await?;
    let query = visit.query();
    let page = page(&query)?;
    let others = number_list(query.text("with"))?;
    let people: Vec<i64> = std::iter::once(person.id).chain(others.into_iter().filter(|other| *other != person.id)).collect();
    let (total, photos) = photos_page(&app.pool, &people, page).await?;
    let company: Vec<(i64, String, i64)> = sqlx::query_as(
        "SELECT p.id, p.name, count(DISTINCT f.image_id) FROM faces_face f JOIN faces_person p ON p.id = f.person_id
         JOIN documents_documentimage i ON i.id = f.image_id JOIN documents_document d ON d.id = i.document_id
         WHERE f.state = 'confirmed' AND NOT d.is_trashed AND p.id <> $1
            AND f.image_id IN (SELECT image_id FROM faces_face WHERE person_id = $1 AND state = 'confirmed')
         GROUP BY p.id, p.name ORDER BY 3 DESC, p.name LIMIT $2",
    )
    .bind(person.id)
    .bind(COMPANY)
    .fetch_all(&app.pool)
    .await?;
    let company = company.into_iter().map(|(id, name, count)| json!({ "id": id, "name": name, "count": count }));
    web::ok(json!({ "total": total, "photos": photos, "together": company.collect::<Vec<_>>() }))
}

/// 待確認的臉，或已確認的臉。
pub async fn faces_of(State(app): State<App>, visit: Visit, Path(id): Path<String>) -> Answer {
    let person = find(&app, &id).await?;
    let settings = Settings::read(&app.pool).await?;
    let query = visit.query();
    let page = page(&query)?;
    let (which, order) = if query.get("state") == Some("confirmed") {
        ("f.state = 'confirmed' AND f.person_id = $1", "f.confirmed_at DESC, f.id DESC")
    } else {
        ("f.state = 'suggested' AND f.suggested_person_id = $1", "f.suggested_score DESC, f.id DESC")
    };
    let (total, rows) = faces_page(&app.pool, which, order, Some(person.id), page).await?;
    let rows: Vec<Value> = rows.iter().map(|face| face.payload(&settings, None)).collect();
    web::ok(json!({ "total": total, "threshold": settings.threshold, "faces": rows }))
}

// ---- 找出更多 ------------------------------------------------------------------------------

/// 請 faces 服務找像這個人的臉，頁面再來問結果。
pub async fn similar(State(app): State<App>, visit: Visit, Path(id): Path<String>, request: Request) -> Answer {
    let user = visit.member()?;
    let person = find(&app, &id).await?;
    let input = Input::read(&app, request).await?;
    let threshold = match input.raw("threshold") {
        Some(value) => value.clone(),
        None => json!(Settings::read(&app.pool).await?.threshold),
    };
    let threshold = one(&threshold, |fields, name| fields.decimal(name, (0.2, 0.9), true)).map_err(Error::Invalid)?;
    if person.confirmed_count == 0 {
        return refuse("先確認至少一張這個人的臉，才能找相似的。");
    }
    let job: i64 = sqlx::query_scalar(
        "INSERT INTO faces_facejob (person_id, status, result, threshold, error, requested_by_id, created_at)
         VALUES ($1, 'pending', '[]', $2, '', $3, now()) RETURNING id",
    )
    .bind(person.id)
    .bind(threshold)
    .bind(user.id)
    .fetch_one(&app.pool)
    .await?;
    Ok(web::reply(StatusCode::ACCEPTED, json!({ "id": job, "status": "pending", "error": "", "faces": [] })))
}

pub async fn job(State(app): State<App>, Path(id): Path<String>) -> Answer {
    type Job = (i64, String, String, Json<Vec<Value>>);
    let sql = "SELECT id, status, error, result FROM faces_facejob WHERE id = $1";
    let job: Option<Job> = sqlx::query_as(sql).bind(number(&id)).fetch_optional(&app.pool).await?;
    let (id, status, error, Json(result)) = job.ok_or(Error::Missing("FaceJob"))?;
    let mut faces = Vec::new();
    if status == "done" {
        let settings = Settings::read(&app.pool).await?;
        let scores: Vec<(i64, f64)> = result.iter().filter_map(|one| Some((one["face"].as_i64()?, one["score"].as_f64()?))).collect();
        let sql = format!("SELECT {FACE} {FACES} WHERE f.id = ANY($1) AND f.state NOT IN ('confirmed', 'ignored')");
        let ids: Vec<i64> = scores.iter().map(|(id, _)| *id).collect();
        let found: Vec<Face> = sqlx::query_as(AssertSqlSafe(sql)).bind(ids).fetch_all(&app.pool).await?;
        for (id, score) in scores {
            faces.extend(found.iter().find(|face| face.id == id).map(|face| face.payload(&settings, Some(score))));
        }
    }
    web::ok(json!({ "id": id, "status": status, "error": error, "faces": faces }))
}

// ---- 臉 ------------------------------------------------------------------------------------

/// 對一張或很多張臉：確認、不是、命名、移出、忽略、取消忽略。
pub async fn act(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    const MOST: usize = 500;
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let action = fields.choice("action", &["confirm", "reject", "name", "unassign", "ignore", "unignore"], true, false);
    let ids = fields.each("faces", true, 1, MOST, |value| one(value, |fields, name| fields.number(name, None, false)));
    let person = if fields.has("person") { fields.number("person", None, false) } else { None };
    let name = fields.text("name", Text { most: 200, ..Text::optional() }).unwrap_or_default();
    fields.done()?;
    let (action, ids) = (action.unwrap_or_default(), ids.unwrap_or_default());
    let mut db = app.pool.begin().await?;
    let mut result = json!({ "done": ids.len() });
    match action.as_str() {
        "confirm" | "reject" => {
            let person = Person::find(&mut db, person).await?;
            if action == "confirm" {
                faces::confirm(&mut db, user.id, &ids, &person).await?;
            } else {
                faces::reject(&mut db, &ids, &person).await?;
            }
        }
        "name" => {
            let person = match person.filter(|person| *person != 0) {
                Some(person) => {
                    let person = Person::find(&mut db, Some(person)).await?;
                    faces::confirm(&mut db, user.id, &ids, &person).await?;
                    person
                }
                None => faces::name(&mut db, user.id, &ids, &name).await?,
            };
            result["person"] = person.brief();
        }
        "unassign" => faces::unassign(&mut db, &ids).await?,
        _ => faces::ignore(&mut db, &ids, action == "ignore").await?,
    }
    db.commit().await?;
    web::ok(result)
}

#[derive(FromRow)]
struct Cut {
    image_id: Uuid,
    document_id: Uuid,
    format: String,
    image_width: i32,
    image_height: i32,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl Cut {
    /// 臉的四周一個正方形（左、上、邊長），以圖片的像素計算，不超出圖片。
    fn square(&self) -> (i64, i64, i64) {
        let (width, height) = (f64::from(self.image_width), f64::from(self.image_height));
        let side = ((self.width * width).max(self.height * height) * FACE_MARGIN).min(width).min(height);
        let side = (side.round_ties_even() as i64).max(1);
        let start = |middle: f64, whole: i32| {
            let at = (middle - side as f64 / 2.0).round_ties_even() as i64;
            at.max(0).min(i64::from(whole) - side)
        };
        let across = (self.x + self.width / 2.0) * width;
        let down = (self.y + self.height / 2.0) * height;
        (start(across, self.image_width), start(down, self.image_height), side)
    }
}

/// 一張臉的小圖；第一次要求時從原圖切出來，和縮圖放在一起。
pub async fn crop(State(app): State<App>, Path(id): Path<String>) -> Answer {
    let cut: Option<Cut> = sqlx::query_as(
        "SELECT f.image_id, i.document_id, i.format, i.width AS image_width, i.height AS image_height, f.x, f.y, f.width, f.height
         FROM faces_face f JOIN documents_documentimage i ON i.id = f.image_id JOIN documents_document d ON d.id = i.document_id
         WHERE f.id = $1 AND NOT d.is_trashed",
    )
    .bind(number(&id))
    .fetch_optional(&app.pool)
    .await?;
    let cut = cut.ok_or(Error::NoPage)?;
    let (left, top, side) = cut.square();
    // 和 Django 版的檔名相同，兩邊可以共用。
    let place = format!("({left}, {top}, {}, {})", left + side, top + side);
    let key: String = Sha256::digest(place.as_bytes()).iter().take(6).map(|byte| format!("{byte:02x}")).collect();
    let part = (left as u32, top as u32, side as u32, side as u32);
    images::small(&app, (cut.document_id, cut.image_id, &cut.format), &format!("face-{key}"), FACE_SIDE, Some(part)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn squares_stay_inside_the_picture() {
        let cut = |x, y, width, height| Cut {
            image_id: Uuid::nil(),
            document_id: Uuid::nil(),
            format: "png".into(),
            image_width: 1000,
            image_height: 500,
            x,
            y,
            width,
            height,
        };
        assert_eq!(cut(0.4, 0.4, 0.1, 0.2).square(), (370, 170, 160));
        assert_eq!(cut(0.0, 0.0, 0.1, 0.2).square(), (0, 0, 160));
        assert_eq!(cut(0.95, 0.9, 0.1, 0.2).square(), (840, 340, 160));
        assert_eq!(cut(0.1, 0.0, 0.8, 1.0).square(), (250, 0, 500));
    }

    #[test]
    fn numbers_in_addresses() {
        assert_eq!(number_list(" 3, ,4,").ok().unwrap(), [3, 4]);
        assert!(number_list("3,x").is_err() && number_list("1.0").is_err());
        assert_eq!(page(&Query::of(Some("offset=-5&limit=9999999999999999999999"))).ok().unwrap(), (0, 200));
        assert!(page(&Query::of(Some("offset="))).is_err());
        assert_eq!(page(&Query::of(None)).ok().unwrap(), (0, 60));
    }
}
