//! 呼叫 km 的 ai 服務（ai/app/server.py）。對應 faces/client.py。它只在內部網路，不保存任何資料。

use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;

use crate::{App, faces};

pub enum Failure {
    /// 沒有回應；和圖片沒有關係。
    Unreachable(String),
    Refused {
        status: u16,
        code: String,
        detail: String,
    },
}

impl Failure {
    pub fn text(&self) -> &str {
        match self {
            Failure::Unreachable(detail) => detail,
            Failure::Refused { code, detail, .. } => {
                if detail.is_empty() {
                    code
                } else {
                    detail
                }
            }
        }
    }
}

/// 圖片裡找到的一張臉。位置是佔整張圖片的比例。
pub struct Found {
    pub place: [f64; 4],
    pub landmarks: Value,
    pub score: f64,
    /// 在送出的圖片裡有幾個像素寬。
    pub size: f64,
    pub blur: f64,
    pub yaw: f64,
    pub embedding: Vec<f32>,
}

pub struct Analysis {
    pub detector: String,
    pub recognizer: String,
    pub faces: Vec<Found>,
}

impl Analysis {
    fn of(body: &Value) -> Option<Analysis> {
        let name = |role: &str| body["model"][role].as_str().map(String::from);
        let faces = body["faces"].as_array()?.iter().map(|face| {
            let quality = |name: &str| face["quality"][name].as_f64();
            let place: Vec<f64> = face["box"].as_array()?.iter().filter_map(Value::as_f64).collect();
            Some(Found {
                place: place.try_into().ok()?,
                landmarks: face["landmarks"].clone(),
                score: face["score"].as_f64()?,
                size: quality("size")?,
                blur: quality("blur")?,
                yaw: quality("yaw")?,
                embedding: faces::vector(&STANDARD.decode(face["embedding"].as_str()?).ok()?),
            })
        });
        Some(Analysis { detector: name("detector")?, recognizer: name("recognizer")?, faces: faces.collect::<Option<_>>()? })
    }
}

fn unreadable() -> Failure {
    Failure::Unreachable("ai 服務的回應無法解讀".into())
}

/// `sent` 是要送出的內容和種類；沒有就是 GET。
async fn call(app: &App, path: &str, seconds: u64, sent: Option<(Vec<u8>, &'static str)>) -> Result<Value, Failure> {
    let url = format!("{}{path}", app.config.ai_url);
    let job = move || {
        let agent: ureq::Agent =
            ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(Duration::from_secs(seconds))).build().into();
        let answer = match sent {
            Some((content, kind)) => agent.post(&url).content_type(kind).send(&content[..]),
            None => agent.get(&url).call(),
        };
        let lost = |error: ureq::Error| Failure::Unreachable(format!("無法連線到 ai 服務：{error}"));
        let mut response = answer.map_err(lost)?;
        let status = response.status().as_u16();
        let body = serde_json::from_str::<Value>(&response.body_mut().read_to_string().map_err(lost)?).ok();
        if status < 400 {
            return body.ok_or_else(unreadable);
        }
        let text = |name: &str| body.as_ref().and_then(|body| body[name].as_str()).unwrap_or("").to_string();
        Err(Failure::Refused { status, code: text("error"), detail: text("detail") })
    };
    tokio::task::spawn_blocking(job).await.unwrap_or_else(|_| Err(Failure::Unreachable("呼叫 ai 服務時中斷了".into())))
}

pub async fn health(app: &App) -> Result<Value, Failure> {
    call(app, "/health", 5, None).await
}

pub async fn models(app: &App) -> Result<Value, Failure> {
    call(app, "/models", 5, None).await
}

pub async fn download(app: &App, package: &str) -> Result<Value, Failure> {
    call(app, &format!("/models/{package}/download"), 10, Some((Vec::new(), "application/json"))).await
}

pub async fn analyze(app: &App, package: &str, jpeg: Vec<u8>) -> Result<Analysis, Failure> {
    let body = call(app, &format!("/face/analyze?model={package}"), 120, Some((jpeg, "image/jpeg"))).await?;
    Analysis::of(&body).ok_or_else(unreadable)
}
