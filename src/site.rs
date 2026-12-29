//! 網站設定（documents_sitesettings，只有一筆）。

use axum::extract::State;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::{FromRow, PgConnection, PgPool};

use crate::{
    App,
    visit::Visit,
    web::{self, Answer},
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
    gallery_layout: String,
    member_download: bool,
    pub cover_ratio: String,
    content_kind: String,
    home_eyebrow: String,
    home_eyebrow_hidden: bool,
    pub html_run_enabled: bool,
    pub require_admin_mfa: bool,
    markdown_max_mb: Option<i16>,
    html_max_mb: Option<i16>,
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

    /// 一份文件最多幾 MB。
    pub fn document_mb(&self, format: &str) -> i64 {
        let chosen = if format == "html" { self.html_max_mb } else { self.markdown_max_mb };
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

/// 網站的外觀設定；管理員另外看得到公告的原始設定。
pub async fn settings(State(app): State<App>, visit: Visit) -> Answer {
    let site = Site::current(&app.pool).await?;
    let shown = site.shown_kind(&app.pool).await?;
    let mut body = json!({
        "name": site.name, "tagline": site.tagline, "notice": site.active_notice(Utc::now()),
        "gallery": {
            "effect": site.lightbox_effect, "speed": site.lightbox_speed, "backdrop": site.lightbox_backdrop,
            "layout": site.gallery_layout, "member_download": site.member_download,
            "respect_reduced_motion": site.lightbox_reduced_motion, "interval": site.lightbox_interval,
        },
        "cover_ratio": site.cover_ratio,
        "wording": { "kind": site.content_kind, "shown": shown, "eyebrow": site.home_eyebrow, "eyebrow_hidden": site.home_eyebrow_hidden },
    });
    if let Some(user) = visit.user()
        && user.acts_as_admin(&app.pool).await?
    {
        body["notice_settings"] = json!({
            "enabled": site.notice_enabled, "text": site.notice_text, "link": site.notice_link, "level": site.notice_level,
            "starts_at": site.notice_starts_at.map(web::time), "ends_at": site.notice_ends_at.map(web::time),
        });
    }
    web::ok(body)
}
