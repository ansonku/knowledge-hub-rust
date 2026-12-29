//! 設定，全部來自環境變數；名稱沿用 Django 版。

use std::{collections::HashSet, path::PathBuf};

use axum::http::{HeaderMap, header};
use chrono_tz::Tz;

use crate::django::Cipher;

pub struct Config {
    pub database_url: String,
    pub listen: String,
    pub public_origin: String,
    pub allowed_hosts: Vec<String>,
    /// 每日瀏覽數以哪個時區換日。Django 版沒有設定 TIME_ZONE，用的是預設的 America/Chicago。
    pub time_zone: Tz,
    /// 簽署 session、連結和 cookie。和 Django 版用同一把時，兩邊可以共用登入。
    pub secret_key: String,
    /// 加密驗證器的密鑰。
    pub mfa: Cipher,
    pub has_mfa_key: bool,
    pub smtp: Option<Smtp>,
    pub google: Option<Google>,
    pub mail_from: String,
    /// 沒有設定 SMTP 時，信件存成這裡的檔案。
    pub mail_dir: PathBuf,
    pub documents: PathBuf,
    /// 和備份服務共用的檔案。
    pub state: PathBuf,
    pub max_batch: i64,
    /// 在這台電腦上開發時，HTML 文件不必開啟網站設定就能執行。
    pub local_html_preview: bool,
    /// 設定了就優先於管理中心存的 Bot token。
    pub telegram_token: Option<String>,
    pub telegram_api: String,
    /// km 的 ai 服務，人臉辨識的計算在那裡做。
    pub ai_url: String,
    /// 備份放在哪裡；要和文件在同一個磁碟，才能用硬連結。
    pub backups: PathBuf,
    /// 程式的版本，寫進備份裡。
    pub revision: String,
    pub hub_version: String,
}

pub struct Smtp {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub tls: bool,
}

/// 用 Google 登入；兩個都有設定才開放。
pub struct Google {
    pub client_id: String,
    pub client_secret: String,
    pub authorize_url: String,
    pub token_url: String,
}

fn var(name: &str, default: &str) -> String {
    std::env::var(name).ok().filter(|value| !value.is_empty()).unwrap_or_else(|| default.to_string())
}

/// 可以用一個 DATABASE_URL，或 Django 版的 POSTGRES_* 幾個變數。
fn database_url() -> Option<String> {
    let whole = var("DATABASE_URL", "");
    if !whole.is_empty() {
        return Some(whole);
    }
    let password = std::env::var("POSTGRES_PASSWORD").ok()?;
    let safe = |text: &str| percent_encoding::utf8_percent_encode(text, percent_encoding::NON_ALPHANUMERIC).to_string();
    let (host, port) = (var("POSTGRES_HOST", "db"), var("POSTGRES_PORT", "5432"));
    Some(format!(
        "postgres://{}:{}@{host}:{port}/{}",
        safe(&var("POSTGRES_USER", "hub")),
        safe(&password),
        safe(&var("POSTGRES_DB", "hub"))
    ))
}

impl Config {
    pub fn from_env() -> Result<Self, Box<dyn std::error::Error>> {
        let secret_key = std::env::var("DJANGO_SECRET_KEY")
            .ok()
            .filter(|key| !key.is_empty())
            .ok_or("請設定 DJANGO_SECRET_KEY，或用 scripts/run.sh 啟動")?;
        let mfa_key = std::env::var("MFA_ENCRYPTION_KEY").ok().filter(|key| !key.is_empty());
        let host = var("SMTP_HOST", "");
        let smtp = if host.is_empty() {
            None
        } else {
            Some(Smtp {
                host,
                port: var("SMTP_PORT", "587").parse()?,
                username: var("SMTP_USERNAME", ""),
                password: var("SMTP_PASSWORD", ""),
                tls: var("SMTP_USE_TLS", "true").to_lowercase() == "true",
            })
        };
        Ok(Config {
            database_url: database_url().ok_or("請設定 DATABASE_URL 或 POSTGRES_PASSWORD，或用 scripts/run.sh 啟動")?,
            listen: var("LISTEN", "127.0.0.1:18090"),
            public_origin: var("PUBLIC_ORIGIN", "http://localhost:18080").trim_end_matches('/').to_string(),
            allowed_hosts: var("DJANGO_ALLOWED_HOSTS", "localhost,127.0.0.1").split(',').map(|host| host.trim().to_lowercase()).collect(),
            time_zone: var("TIME_ZONE", "America/Chicago").parse()?,
            mfa: Cipher::new(mfa_key.as_deref(), &secret_key).ok_or("MFA_ENCRYPTION_KEY 的格式不正確")?,
            has_mfa_key: mfa_key.is_some(),
            secret_key,
            smtp,
            google: Some((var("GOOGLE_CLIENT_ID", ""), var("GOOGLE_CLIENT_SECRET", "")))
                .filter(|(id, secret)| !id.is_empty() && !secret.is_empty())
                .map(|(client_id, client_secret)| Google {
                    client_id,
                    client_secret,
                    authorize_url: var("GOOGLE_AUTHORIZE_URL", "https://accounts.google.com/o/oauth2/v2/auth"),
                    token_url: var("GOOGLE_TOKEN_URL", "https://oauth2.googleapis.com/token"),
                }),
            mail_from: var("SMTP_FROM_EMAIL", "knowledge-hub@localhost"),
            mail_dir: var("MAIL_DIR", "/tmp/hub-mail").into(),
            documents: var("DOCUMENT_STORAGE", "/var/lib/knowledge-hub/documents").into(),
            ai_url: var("AI_URL", "http://ai:8000").trim_end_matches('/').to_string(),
            state: var("STATE_DIR", "/var/lib/knowledge-hub/state").into(),
            max_batch: var("DOCUMENT_MAX_BATCH", "20").parse()?,
            backups: var("BACKUP_ROOT", "/srv/deploy/backups/site").into(),
            revision: var("HUB_REVISION", ""),
            hub_version: var("HUB_VERSION", ""),
            telegram_api: var("TELEGRAM_API_BASE", "https://api.telegram.org").trim_end_matches('/').to_string(),
            telegram_token: Some(var("TELEGRAM_BOT_TOKEN", "").trim().to_string()).filter(|token| !token.is_empty()),
            local_html_preview: var("LOCAL_HTML_PREVIEW", "false").to_lowercase() == "true",
        })
    }

    pub fn is_https(&self) -> bool {
        self.public_origin.starts_with("https://")
    }

    /// Django 的 ALLOWED_HOSTS：完全相同、`*`，或以 `.` 開頭代表包含子網域。
    pub fn allows_host(&self, headers: &HeaderMap) -> bool {
        let Some(host) = headers.get(header::HOST).and_then(|value| value.to_str().ok()) else { return false };
        self.allows_name(host)
    }

    /// 這個網站的所有網域，用來認出連到自己的連結。
    pub fn host_names(&self) -> HashSet<String> {
        let origin = self.public_origin.split_once("://").map_or("", |(_, place)| place);
        let own = origin.split(['/', ':']).next().unwrap_or("").to_lowercase();
        let others = self.allowed_hosts.iter().filter(|host| *host != "*").map(|host| host.trim_start_matches('.').to_string());
        others.chain([own]).filter(|host| !host.is_empty()).collect()
    }

    pub fn allows_name(&self, host: &str) -> bool {
        let host = host.to_lowercase();
        let name = match host.rsplit_once(':') {
            Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
            _ => &host,
        };
        self.allowed_hosts.iter().any(|allowed| {
            allowed == "*" || allowed == name || (allowed.starts_with('.') && (name == &allowed[1..] || name.ends_with(allowed.as_str())))
        })
    }
}
