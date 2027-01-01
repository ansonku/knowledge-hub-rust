//! 網站設定（documents_sitesettings，只有一筆）。

use std::sync::LazyLock;

use axum::{
    extract::{Request, State},
    http::Method,
};
use chrono::{DateTime, SubsecRound, Utc};
use fancy_regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value, json};
use sqlx::{FromRow, PgConnection, PgPool};
use unicode_normalization::UnicodeNormalization;

use crate::{
    App, files, images,
    input::{Input, Text},
    text::is_space,
    users::{User, audit},
    visit::Visit,
    web::{self, Answer, Error},
};

#[derive(FromRow)]
pub struct Site {
    pub name: String,
    pub tagline: String,
    notice_enabled: bool,
    notice_text: String,
    notice_link: String,
    notice_level: String,
    notice_starts_at: Option<DateTime<Utc>>,
    notice_ends_at: Option<DateTime<Utc>>,
    notice_updated_at: Option<DateTime<Utc>>,
    lightbox_effect: String,
    lightbox_speed: String,
    lightbox_backdrop: i16,
    lightbox_reduced_motion: bool,
    lightbox_interval: i16,
    pub gallery_layout: String,
    member_download: bool,
    pub cover_ratio: String,
    content_kind: String,
    home_eyebrow: String,
    home_eyebrow_hidden: bool,
    pub html_run_enabled: bool,
    pub require_admin_mfa: bool,
    markdown_max_mb: Option<i16>,
    html_max_mb: Option<i16>,
    pdf_max_mb: Option<i16>,
    image_max_mb: Option<i16>,
    video_max_mb: Option<i16>,
    pub storage_limit: Option<i64>,
}

impl Default for Site {
    fn default() -> Self {
        Site {
            name: "Knowledge Hub".into(),
            tagline: "團隊成員撰寫並審核後公開的技術規範、操作指南與參考文件。".into(),
            notice_enabled: false,
            notice_text: String::new(),
            notice_link: String::new(),
            notice_level: "info".into(),
            notice_starts_at: None,
            notice_ends_at: None,
            notice_updated_at: None,
            lightbox_effect: "center".into(),
            lightbox_speed: "normal".into(),
            lightbox_backdrop: 92,
            lightbox_reduced_motion: true,
            lightbox_interval: 5,
            gallery_layout: "justified".into(),
            member_download: true,
            cover_ratio: "4:3".into(),
            content_kind: "auto".into(),
            home_eyebrow: String::new(),
            home_eyebrow_hidden: false,
            html_run_enabled: false,
            require_admin_mfa: false,
            markdown_max_mb: None,
            html_max_mb: None,
            pdf_max_mb: None,
            image_max_mb: None,
            video_max_mb: None,
            storage_limit: None,
        }
    }
}

impl Site {
    pub async fn current(pool: &PgPool) -> sqlx::Result<Self> {
        let found = sqlx::query_as("SELECT * FROM documents_sitesettings WHERE id = 1").fetch_optional(pool).await?;
        Ok(found.unwrap_or_default())
    }

    /// 現在要顯示的公告；每次編輯後 id 都會改變。
    pub fn active_notice(&self, now: DateTime<Utc>) -> Option<Value> {
        let early = self.notice_starts_at.is_some_and(|start| now < start);
        let over = self.notice_ends_at.is_some_and(|end| now >= end);
        if !self.notice_enabled || self.notice_text.is_empty() || early || over {
            return None;
        }
        let id = self.notice_updated_at.map_or("0".to_string(), |at| format!("{}.{:06}", at.timestamp(), at.timestamp_subsec_micros()));
        Some(json!({ "id": id, "text": self.notice_text, "link": self.notice_link, "level": self.notice_level }))
    }

    /// 確定有這一筆，並鎖住它。
    pub async fn lock(db: &mut PgConnection) -> sqlx::Result<Self> {
        let site = Site::default();
        sqlx::query(
            "INSERT INTO documents_sitesettings (id, name, tagline, updated_at, notice_enabled, notice_level, notice_link, notice_text,
                gallery_layout, lightbox_backdrop, lightbox_effect, lightbox_speed, member_download, lightbox_reduced_motion,
                lightbox_interval, require_admin_mfa, html_run_enabled, cover_ratio, content_kind, home_eyebrow, home_eyebrow_hidden)
             VALUES (1, $1, $2, now(), false, $3, '', '', $4, $5, $6, $7, true, true, $8, false, false, $9, $10, '', false)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(site.name)
        .bind(site.tagline)
        .bind(site.notice_level)
        .bind(site.gallery_layout)
        .bind(site.lightbox_backdrop)
        .bind(site.lightbox_effect)
        .bind(site.lightbox_speed)
        .bind(site.lightbox_interval)
        .bind(site.cover_ratio)
        .bind(site.content_kind)
        .execute(&mut *db)
        .await?;
        sqlx::query_as("SELECT * FROM documents_sitesettings WHERE id = 1 FOR UPDATE").fetch_one(db).await
    }

    /// 存回管理員改得到的所有設定。
    pub async fn save(&self, db: &mut PgConnection, user: &User) -> sqlx::Result<()> {
        sqlx::query(
            "UPDATE documents_sitesettings SET updated_at = clock_timestamp(), updated_by_id = $1, name = $2, tagline = $3,
                notice_enabled = $4, notice_text = $5, notice_link = $6, notice_level = $7, notice_starts_at = $8, notice_ends_at = $9,
                notice_updated_at = $10, lightbox_effect = $11, lightbox_speed = $12, lightbox_backdrop = $13,
                lightbox_reduced_motion = $14, lightbox_interval = $15, gallery_layout = $16, member_download = $17,
                cover_ratio = $18, content_kind = $19, home_eyebrow = $20, home_eyebrow_hidden = $21, markdown_max_mb = $22,
                html_max_mb = $23, image_max_mb = $24, video_max_mb = $25, storage_limit = $26,
                pdf_max_mb = $27 WHERE id = 1",
        )
        .bind(user.id)
        .bind(&self.name)
        .bind(&self.tagline)
        .bind(self.notice_enabled)
        .bind(&self.notice_text)
        .bind(&self.notice_link)
        .bind(&self.notice_level)
        .bind(self.notice_starts_at)
        .bind(self.notice_ends_at)
        .bind(self.notice_updated_at)
        .bind(&self.lightbox_effect)
        .bind(&self.lightbox_speed)
        .bind(self.lightbox_backdrop)
        .bind(self.lightbox_reduced_motion)
        .bind(self.lightbox_interval)
        .bind(&self.gallery_layout)
        .bind(self.member_download)
        .bind(&self.cover_ratio)
        .bind(&self.content_kind)
        .bind(&self.home_eyebrow)
        .bind(self.home_eyebrow_hidden)
        .bind(self.markdown_max_mb)
        .bind(self.html_max_mb)
        .bind(self.image_max_mb)
        .bind(self.video_max_mb)
        .bind(self.storage_limit)
        .bind(self.pdf_max_mb)
        .execute(db)
        .await?;
        Ok(())
    }

    /// 一種檔案自己的上限（MB）；沒有設定時是空的。
    pub fn own_limit(&mut self, kind: &str) -> &mut Option<i16> {
        match kind {
            "markdown" => &mut self.markdown_max_mb,
            "html" => &mut self.html_max_mb,
            "pdf" => &mut self.pdf_max_mb,
            "image" => &mut self.image_max_mb,
            _ => &mut self.video_max_mb,
        }
    }

    /// 一份文件最多幾 MB。
    pub fn document_mb(&self, format: &str) -> i64 {
        let chosen = match format {
            "html" => self.html_max_mb,
            "pdf" => self.pdf_max_mb,
            _ => self.markdown_max_mb,
        };
        chosen.filter(|&mb| mb != 0).map_or(50, i64::from)
    }

    pub fn image_mb(&self) -> i64 {
        self.image_max_mb.filter(|&mb| mb != 0).map_or(10, i64::from)
    }

    pub fn video_mb(&self) -> i64 {
        self.video_max_mb.filter(|&mb| mb != 0).map_or(200, i64::from)
    }

    /// 瀏覽器在上傳前檢查的大小限制。
    pub fn file_limits(&self, max_batch: i64) -> Value {
        let bytes = |mb: Option<i16>, default: i64| mb.filter(|&mb| mb != 0).map_or(default, i64::from) * 1024 * 1024;
        json!({
            "markdown_bytes": bytes(self.markdown_max_mb, 50), "html_bytes": bytes(self.html_max_mb, 50),
            "pdf_bytes": bytes(self.pdf_max_mb, 50),
            "image_bytes": self.image_mb() * 1024 * 1024, "video_bytes": self.video_mb() * 1024 * 1024, "batch": max_batch,
        })
    }

    /// 公開站怎麼稱呼內容；「自動」時看公開了什麼。
    async fn shown_kind(&self, pool: &PgPool) -> sqlx::Result<String> {
        if self.content_kind != "auto" {
            return Ok(self.content_kind.clone());
        }
        let (total, albums): (i64, i64) = sqlx::query_as(
            "SELECT count(*), count(*) FILTER (WHERE d.presentation = 'gallery' AND d.format = 'md')
             FROM documents_articlepublication p JOIN documents_document d ON d.id = p.document_id WHERE NOT d.is_trashed",
        )
        .fetch_one(pool)
        .await?;
        Ok(if albums == 0 {
            "article"
        } else if total > albums {
            "mixed"
        } else {
            "album"
        }
        .to_string())
    }
}

/// 網站的外觀設定；管理員另外看得到公告的原始設定。`shown` 把公告的時間寫成文字。
async fn payload(app: &App, visit: &Visit, site: &Site, shown: impl Fn(DateTime<Utc>) -> String) -> Answer {
    let kind = site.shown_kind(&app.pool).await?;
    let mut body = json!({
        "name": site.name, "tagline": site.tagline, "notice": site.active_notice(Utc::now()),
        "gallery": {
            "effect": site.lightbox_effect, "speed": site.lightbox_speed, "backdrop": site.lightbox_backdrop,
            "layout": site.gallery_layout, "member_download": site.member_download,
            "respect_reduced_motion": site.lightbox_reduced_motion, "interval": site.lightbox_interval,
        },
        "cover_ratio": site.cover_ratio,
        "wording": { "kind": site.content_kind, "shown": kind, "eyebrow": site.home_eyebrow, "eyebrow_hidden": site.home_eyebrow_hidden },
    });
    if let Some(user) = visit.user()
        && user.acts_as_admin(&app.pool).await?
    {
        body["notice_settings"] = json!({
            "enabled": site.notice_enabled, "text": site.notice_text, "link": site.notice_link, "level": site.notice_level,
            "starts_at": site.notice_starts_at.map(&shown), "ends_at": site.notice_ends_at.map(&shown),
        });
    }
    web::ok(body)
}

/// 任何人都能看；只有管理員能改名稱和介紹。
pub async fn settings(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    if visit.method != Method::PATCH {
        return payload(&app, &visit, &Site::current(&app.pool).await?, web::time).await;
    }
    let user = visit.require_admin().await?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let name = fields.text("name", Text { most: 60, ..Text::required() });
    let tagline = fields.text("tagline", Text { most: 160, blank: true, ..Text::required() });
    fields.done()?;
    let mut db = app.pool.begin().await?;
    let mut site = Site::lock(&mut db).await?;
    site.name = name.unwrap_or_default();
    site.tagline = tagline.unwrap_or_default();
    site.save(&mut db, &user).await?;
    db.commit().await?;
    payload(&app, &visit, &site, web::time).await
}

/// 記下改了什麼；沒有變時不記。
fn change<T: PartialEq + Serialize>(changes: &mut Map<String, Value>, name: &str, current: &mut T, wanted: Option<T>) {
    if let Some(wanted) = wanted.filter(|wanted| wanted != current) {
        changes.insert(name.into(), json!({ "from": current, "to": wanted }));
        *current = wanted;
    }
}

/// 燈箱怎麼打開，以及相簿預設的排列。
pub async fn gallery(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let effect = fields.choice("effect", &["center", "zoom", "fade"], true, false);
    let speed = fields.choice("speed", &["fast", "normal", "slow"], true, false);
    let backdrop = fields.number("backdrop", Some((60, 100)), false);
    let layout = fields.choice("layout", &["justified", "grid", "masonry", "vertical", "carousel"], true, false);
    let download = fields.flag("member_download", true);
    let reduced = fields.flag("respect_reduced_motion", true);
    // 舊的頁面不會送這一項，沒有就不改。
    let interval = fields.choice("interval", &["3", "5", "8", "12"], false, false);
    fields.done()?;
    let mut db = app.pool.begin().await?;
    let mut site = Site::lock(&mut db).await?;
    let mut changes = Map::new();
    change(&mut changes, "effect", &mut site.lightbox_effect, effect);
    change(&mut changes, "speed", &mut site.lightbox_speed, speed);
    change(&mut changes, "backdrop", &mut site.lightbox_backdrop, backdrop.map(|value| value as i16));
    change(&mut changes, "layout", &mut site.gallery_layout, layout);
    change(&mut changes, "member_download", &mut site.member_download, download);
    change(&mut changes, "respect_reduced_motion", &mut site.lightbox_reduced_motion, reduced);
    change(&mut changes, "interval", &mut site.lightbox_interval, interval.and_then(|value| value.parse().ok()));
    if !changes.is_empty() {
        site.save(&mut db, &user).await?;
        audit(&mut db, "site_gallery_updated", user.id, Some(user.id), json!({ "gallery": changes })).await?;
    }
    db.commit().await?;
    payload(&app, &visit, &site, web::time).await
}

/// 卡片封面的形狀。
pub async fn cover(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let ratio = fields.choice("ratio", &["4:3", "3:2", "16:10"], true, false);
    fields.done()?;
    let mut db = app.pool.begin().await?;
    let mut site = Site::lock(&mut db).await?;
    let mut changes = Map::new();
    change(&mut changes, "cover_ratio", &mut site.cover_ratio, ratio);
    if !changes.is_empty() {
        site.save(&mut db, &user).await?;
        audit(&mut db, "site_cover_ratio_updated", user.id, Some(user.id), json!(changes)).await?;
    }
    db.commit().await?;
    if !changes.is_empty() {
        // 舊形狀的封面不會再用到，新的在第一次要求時產生。
        let root = app.config.documents.clone();
        files::work(move || {
            images::remove_covers(&root);
            Ok(())
        })
        .await?;
    }
    payload(&app, &visit, &site, web::time).await
}

/// 公開站怎麼稱呼內容，以及網站名稱上面那一行。
pub async fn wording(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let kind = fields.choice("kind", &["auto", "article", "album", "mixed"], true, false);
    let eyebrow = fields.text("eyebrow", Text { most: 20, blank: true, ..Text::required() });
    let hidden = fields.flag("eyebrow_hidden", true);
    fields.done()?;
    let mut db = app.pool.begin().await?;
    let mut site = Site::lock(&mut db).await?;
    let mut changes = Map::new();
    change(&mut changes, "kind", &mut site.content_kind, kind);
    change(&mut changes, "eyebrow", &mut site.home_eyebrow, eyebrow);
    change(&mut changes, "eyebrow_hidden", &mut site.home_eyebrow_hidden, hidden);
    if !changes.is_empty() {
        site.save(&mut db, &user).await?;
        audit(&mut db, "site_wording_updated", user.id, Some(user.id), json!({ "wording": changes })).await?;
    }
    db.commit().await?;
    payload(&app, &visit, &site, web::time).await
}

/// 每一頁最上面的公告。
pub async fn notice(State(app): State<App>, visit: Visit, request: Request) -> Answer {
    let user = visit.member()?;
    let input = Input::read(&app, request).await?;
    let mut fields = input.fields();
    let enabled = fields.flag("enabled", true).unwrap_or_default();
    let text = fields.text("text", Text { most: 120, blank: true, ..Text::required() }).unwrap_or_default();
    // 只有一行純文字。
    let text = text.split(is_space).filter(|word| !word.is_empty()).collect::<Vec<_>>().join(" ");
    let link = fields.text("link", Text { most: 300, blank: true, ..Text::optional() }).unwrap_or_default();
    if !link.is_empty() && !is_own_path(&link) && !is_url(&link) {
        fields.fail("link", &["連結必須是 http(s) 網址，或以 / 開頭的站內路徑。"]);
    }
    let level = fields.choice("level", &["info", "warning", "urgent"], true, false).unwrap_or_default();
    let starts = fields.time("starts_at", app.config.time_zone);
    let ends = fields.time("ends_at", app.config.time_zone);
    fields.done()?;
    if enabled && text.is_empty() {
        return Err(Error::Invalid(json!({ "text": ["開啟公告時必須填寫內容。"] })));
    }
    if starts.zip(ends).is_some_and(|(starts, ends)| ends <= starts) {
        return Err(Error::Invalid(json!({ "ends_at": ["結束時間必須晚於開始時間。"] })));
    }
    let mut db = app.pool.begin().await?;
    let mut site = Site::lock(&mut db).await?;
    let action = match (site.notice_enabled, enabled) {
        (false, true) => "site_notice_enabled",
        (true, false) => "site_notice_disabled",
        _ => "site_notice_updated",
    };
    (site.notice_enabled, site.notice_text, site.notice_link, site.notice_level) = (enabled, text, link, level);
    (site.notice_starts_at, site.notice_ends_at) = (starts, ends);
    // 資料庫只存到百萬分之一秒，公告的 id 要和之後讀到的相同。
    site.notice_updated_at = Some(Utc::now().trunc_subsecs(6));
    site.save(&mut db, &user).await?;
    audit(&mut db, action, user.id, Some(user.id), json!({})).await?;
    db.commit().await?;
    payload(&app, &visit, &site, |at| web::local_time(&app, at)).await
}

fn is_own_path(link: &str) -> bool {
    link.starts_with('/') && !link.starts_with("//") && !link.contains('\\')
}

/// Django 的 URLValidator 收得下的 http(s) 網址。
fn is_url(url: &str) -> bool {
    static SHAPE: LazyLock<Regex> = LazyLock::new(|| {
        const WORD: &str = "a-z\u{a1}-\u{ffff}";
        const BLANK: &str = r"\s\x1c-\x1f";
        let part = r"(?:0|25[0-5]|2[0-4][0-9]|1[0-9]?[0-9]?|[1-9][0-9]?)";
        let host = format!(
            r"[{WORD}0-9](?:[{WORD}0-9-]{{0,61}}[{WORD}0-9])?(?:\.(?!-)[{WORD}0-9-]{{1,63}}(?<!-))*\.(?!-)(?:[{WORD}-]{{2,63}}|xn--[a-z0-9]{{1,59}})(?<!-)\.?"
        );
        Regex::new(&format!(
            r"(?i)\A[a-z0-9.+-]*://(?:[^{BLANK}:@/]+(?::[^{BLANK}:@/]*)?@)?(?:{part}(?:\.{part}){{3}}|\[[0-9a-f:.]+\]|{host}|localhost)(?::[0-9]{{1,5}})?(?:[/?#][^{BLANK}]*)?\z"
        ))
        .expect("固定的規則")
    });
    let Some((scheme, rest)) = url.split_once("://") else { return false };
    if !["http", "https"].contains(&scheme.to_lowercase().as_str()) || !SHAPE.is_match(url).unwrap_or(false) {
        return false;
    }
    let place = rest.split(['/', '?', '#']).next().unwrap_or("");
    let (person, host) = place.rsplit_once('@').unwrap_or(("", place));
    if person.contains(['[', ']']) || hides_a_mark(place) {
        return false;
    }
    match host.strip_prefix('[').and_then(|rest| rest.split_once(']')) {
        Some((address, _)) => address.parse::<std::net::Ipv6Addr>().is_ok(),
        None => (1..=253).contains(&host.split(':').next().unwrap_or("").chars().count()),
    }
}

/// 有些字在標準化之後會變成網址的分隔符號，瀏覽器會連到別的網站。
fn hides_a_mark(place: &str) -> bool {
    let plain: String = place.chars().filter(|c| !"@:#?".contains(*c)).collect();
    let normal: String = plain.nfkc().collect();
    normal != plain && normal.contains(['/', '?', '#', '@', ':'])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notice_links_must_be_real_addresses() {
        for url in ["http://a.com", "HTTPS://例子.測試/路徑?q=1#x", "http://localhost:8080/", "http://user:pw@1.2.3.4", "http://[::1]:80/"]
        {
            assert!(is_url(url), "{url}");
        }
        for url in [
            "ftp://a.com",
            "http://a",
            "http://-a.com",
            "http://a.com/x y",
            "http://[::g]/",
            "http://a.com:123456",
            "javascript:x",
            "http://a\u{2100}b.com",
        ] {
            assert!(!is_url(url), "{url}");
        }
    }
}
