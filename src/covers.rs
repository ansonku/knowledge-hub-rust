//! 卡片封面：自己選的封面，或相簿的第一張圖。對應 covers.py 與 cover_crop.py。

use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

use regex::Regex;
use serde_json::{Value, json};
use sqlx::{PgPool, types::Json};
use uuid::Uuid;

use crate::site::Site;

pub static REFERENCE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("/api/images/([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})/").expect("固定的規則"));

pub fn shape(ratio: &str) -> (i64, i64) {
    match ratio {
        "3:2" => (3, 2),
        "16:10" => (16, 10),
        _ => (4, 3),
    }
}

pub fn crop_height(width: i64, ratio: &str) -> i64 {
    let (across, down) = shape(ratio);
    (width * down / across).max(1)
}

pub fn largest_width((width, height): (i64, i64), ratio: &str) -> i64 {
    let (across, down) = shape(ratio);
    width.min((height * across / down).max(1))
}

/// 一個範圍和比例的代號，也是裁切後檔案的名稱。
pub fn crop_key((x, y, width): (i64, i64, i64), ratio: &str) -> String {
    let (across, down) = shape(ratio);
    format!("{x}-{y}-{width}-{across}x{down}")
}

/// 網址裡的範圍只是讓瀏覽器不要拿到舊圖。
pub fn crop_url(image: Uuid, part: (i64, i64, i64), ratio: &str) -> String {
    format!("/api/images/{image}/cover/?v={}", crop_key(part, ratio))
}

/// 作者選的範圍，換算成目前卡片的比例：中心和寬度不變，並保持在圖片裡。
pub fn placed(stored: &Value, (image_width, image_height): (i64, i64), ratio: &str) -> (i64, i64, i64) {
    let of = |key: &str| stored[key].as_i64().unwrap_or(0);
    let width = of("width");
    // 比例成為設定以前存的是 4:3 的矩形。
    let (cx, cy) =
        if stored.get("cx").is_some() { (of("cx"), of("cy")) } else { (of("x") + width / 2, of("y") + crop_height(width, "4:3") / 2) };
    let width = width.min(largest_width((image_width, image_height), ratio)).max(1);
    let height = crop_height(width, ratio);
    ((cx - width / 2).max(0).min(image_width - width), (cy - height / 2).max(0).min(image_height - height), width)
}

type Row = (Uuid, String, String, Option<Uuid>, Option<Json<Value>>);

/// 給相簿卡片加上封面和張數。訪客只看得到已公開內文裡的圖片，成員看的是目前版本。
pub async fn add_covers(pool: &PgPool, site: &Site, public: bool, cards: &mut [Value]) -> sqlx::Result<()> {
    let ids: Vec<Uuid> = cards.iter().filter_map(card_id).collect();
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT id, presentation, format, cover_image_id, cover_crop FROM documents_document
         WHERE id = ANY($1) AND (cover_image_id IS NOT NULL OR (presentation = 'gallery' AND format = 'md'))",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await?;
    if rows.is_empty() {
        return Ok(());
    }
    let albums: Vec<Uuid> = rows.iter().filter(|row| row.1 == "gallery" && row.2 == "md").map(|row| row.0).collect();
    let pictures = own_pictures(pool, public, &albums).await?;
    let first = |row: &Row| row.3.or_else(|| pictures.get(&row.0).and_then(|images| images.first().copied()));
    let shown: Vec<Uuid> = rows.iter().filter_map(first).collect();
    let sizes: Vec<(Uuid, i32, i32)> =
        sqlx::query_as("SELECT id, width, height FROM documents_documentimage WHERE id = ANY($1)").bind(&shown).fetch_all(pool).await?;
    let sizes: HashMap<Uuid, (i64, i64)> = sizes.into_iter().map(|(id, width, height)| (id, (width.into(), height.into()))).collect();

    let mut covers: HashMap<Uuid, Value> = HashMap::new();
    for row in &rows {
        let count = albums.contains(&row.0).then(|| pictures.get(&row.0).map_or(0, Vec::len));
        let image = first(row);
        let mut cover = json!({ "url": image.map(|id| format!("/api/images/{id}/thumb/")), "count": count });
        if let Some(image) = image
            && let Some(&size) = sizes.get(&image)
        {
            let crop = row.4.as_ref().map(|crop| &crop.0).filter(|crop| row.3.is_some() && crop.as_object().is_some_and(|c| !c.is_empty()));
            let (width, height) = match crop {
                Some(crop) => {
                    let part = placed(crop, size, &site.cover_ratio);
                    cover["url"] = json!(crop_url(image, part, &site.cover_ratio));
                    (part.2, crop_height(part.2, &site.cover_ratio))
                }
                None => size,
            };
            cover["width"] = json!(width);
            cover["height"] = json!(height);
        }
        covers.insert(row.0, cover);
    }
    for card in cards {
        let Some(cover) = card_id(card).and_then(|id| covers.get(&id)) else { continue };
        card["cover"] = cover.clone();
        if let Some(count) = cover["count"].as_u64()
            && card.get("excerpt").is_some()
        {
            card["excerpt"] = json!(if count > 0 { format!("相簿 · {count} 張圖片") } else { "相簿".to_string() });
        }
    }
    Ok(())
}

fn card_id(card: &Value) -> Option<Uuid> {
    card["document_id"].as_str().and_then(|id| Uuid::parse_str(id).ok())
}

/// 每本相簿內文裡、屬於自己的圖片，依出現的順序。
async fn own_pictures(pool: &PgPool, public: bool, albums: &[Uuid]) -> sqlx::Result<HashMap<Uuid, Vec<Uuid>>> {
    if albums.is_empty() {
        return Ok(HashMap::new());
    }
    let sql = if public {
        "SELECT document_id, left(body, 200000) FROM documents_articlepublication WHERE document_id = ANY($1)"
    } else {
        "SELECT d.id, left(coalesce(v.search_text, ''), 200000) FROM documents_document d
         LEFT JOIN documents_version v ON v.id = d.current_version_id WHERE d.id = ANY($1)"
    };
    let texts: Vec<(Uuid, String)> = sqlx::query_as(sql).bind(albums).fetch_all(pool).await?;
    pictures_in(pool, &texts).await
}

/// 每份文件的文字裡、屬於自己的圖片，依出現的順序。
pub async fn pictures_in(pool: &PgPool, texts: &[(Uuid, String)]) -> sqlx::Result<HashMap<Uuid, Vec<Uuid>>> {
    let mut wanted: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    for (document, text) in texts {
        let images = wanted.entry(*document).or_default();
        let mut seen = HashSet::new();
        for found in REFERENCE.captures_iter(text) {
            if let Some(id) = found.get(1).and_then(|id| Uuid::parse_str(id.as_str()).ok())
                && seen.insert(id)
            {
                images.push(id);
            }
        }
    }
    let all: Vec<Uuid> = wanted.values().flatten().copied().collect();
    let owned: Vec<(Uuid, Uuid)> =
        sqlx::query_as("SELECT document_id, id FROM documents_documentimage WHERE id = ANY($1)").bind(&all).fetch_all(pool).await?;
    let owned: HashSet<(Uuid, Uuid)> = owned.into_iter().collect();
    for (document, images) in &mut wanted {
        images.retain(|image| owned.contains(&(*document, *image)));
    }
    Ok(wanted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_stays_inside_the_picture() {
        assert_eq!(placed(&json!({"cx": 10, "cy": 10, "width": 400}), (1000, 800), "4:3"), (0, 0, 400));
        assert_eq!(placed(&json!({"cx": 990, "cy": 790, "width": 400}), (1000, 800), "16:10"), (600, 550, 400));
    }

    #[test]
    fn old_parts_were_four_by_three() {
        assert_eq!(placed(&json!({"x": 100, "y": 100, "width": 400}), (1000, 800), "4:3"), (100, 100, 400));
    }
}
