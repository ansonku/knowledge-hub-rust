//! 唯一和 Telegram Bot API 聯絡的地方。對應 messaging/channels/telegram.py。

use std::{io::Read, time::Duration};

use serde_json::{Value, json};

use crate::App;

/// Telegram 一則訊息最多幾個字。
const MAX_TEXT: usize = 4096;

#[derive(Debug, Clone)]
pub struct Failure {
    /// HTTP 狀態；0 是連不上。
    pub status: u16,
    pub description: String,
    pub retry_after: Option<i64>,
}

impl Failure {
    fn new(status: u16, description: impl Into<String>) -> Failure {
        Failure { status, description: description.into(), retry_after: None }
    }
}

#[derive(Clone)]
pub struct Client {
    base: String,
    token: String,
}

/// 錯誤裡不能有網址，因為網址包含 token。
fn reason(error: &ureq::Error) -> String {
    match error {
        ureq::Error::Timeout(_) => "等待太久".into(),
        ureq::Error::HostNotFound => "找不到主機".into(),
        ureq::Error::Io(error) => error.kind().to_string(),
        _ => "連線中斷".into(),
    }
}

impl Client {
    pub fn new(app: &App, token: &str) -> Client {
        Client { base: app.config.telegram_api.clone(), token: token.into() }
    }

    fn agent(seconds: u64) -> ureq::Agent {
        ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(Duration::from_secs(seconds))).build().into()
    }

    async fn call(&self, method: &str, seconds: u64, params: Value) -> Result<Value, Failure> {
        let url = format!("{}/bot{}/{method}", self.base, self.token);
        let job = move || -> Result<Value, Failure> {
            let lost = |error: ureq::Error| Failure::new(0, format!("無法連線到 Telegram：{}", reason(&error)));
            let mut response = Self::agent(seconds).post(&url).send_json(&params).map_err(lost)?;
            let status = response.status().as_u16();
            let text = response.body_mut().read_to_string().map_err(lost)?;
            let body: Option<Value> = serde_json::from_str(&text).ok();
            if status < 400 && body.is_none() {
                return Err(Failure::new(0, "Telegram 的回應無法解讀"));
            }
            let mut body = body.unwrap_or(Value::Null);
            if status < 400 && body["ok"] == true {
                return Ok(body["result"].take());
            }
            Err(Failure {
                status: if status < 400 { body["error_code"].as_u64().unwrap_or(0) as u16 } else { status },
                description: body["description"].as_str().unwrap_or("").into(),
                retry_after: body["parameters"]["retry_after"].as_i64(),
            })
        };
        tokio::task::spawn_blocking(job).await.unwrap_or_else(|_| Err(Failure::new(0, "無法連線到 Telegram")))
    }

    /// Bot 的名稱。
    pub async fn name(&self) -> Result<Option<String>, Failure> {
        let me = self.call("getMe", 15, json!({})).await?;
        Ok(me["username"].as_str().filter(|name| !name.is_empty()).map(str::to_string))
    }

    /// 等人傳訊息給 bot；沒有的話最多等 `wait` 秒。
    pub async fn updates(&self, offset: i64, wait: u64) -> Result<Vec<Value>, Failure> {
        let params = json!({ "offset": offset, "timeout": wait, "allowed_updates": ["message", "callback_query"] });
        Ok(self.call("getUpdates", wait + 10, params).await?.as_array().cloned().unwrap_or_default())
    }

    pub async fn send(&self, chat: i64, text: &str, markup: Option<&Value>) -> Result<(), Failure> {
        self.call("sendMessage", 15, message(json!({ "chat_id": chat }), text, markup)).await.map(drop)
    }

    /// 改掉 bot 送過的訊息；沒有 `markup` 時按鈕也會消失。
    pub async fn edit(&self, chat: i64, id: &Value, text: &str, markup: Option<&Value>) -> Result<(), Failure> {
        self.call("editMessageText", 15, message(json!({ "chat_id": chat, "message_id": id }), text, markup)).await.map(drop)
    }

    /// 回應按鈕，不然 Telegram 會一直顯示處理中。
    pub async fn answer(&self, callback: &Value, text: &str) -> Result<(), Failure> {
        let text: String = text.chars().take(200).collect();
        self.call("answerCallbackQuery", 15, json!({ "callback_query_id": callback, "text": text })).await.map(drop)
    }

    /// 下載一個檔案，超過 `most` 就拒絕。
    pub async fn download(&self, file: &str, most: u64) -> Result<Vec<u8>, Failure> {
        let found = self.call("getFile", 15, json!({ "file_id": file })).await?;
        let Some(path) = found["file_path"].as_str() else { return Err(Failure::new(0, "")) };
        let url = format!("{}/file/bot{}/{path}", self.base, self.token);
        let job = move || {
            let lost = |why: String| Failure::new(0, format!("無法下載檔案：{why}"));
            let mut response = Self::agent(60).get(&url).call().map_err(|error| lost(reason(&error)))?;
            let status = response.status().as_u16();
            if status >= 400 {
                return Err(Failure::new(status, "無法下載檔案"));
            }
            let mut content = Vec::new();
            response.body_mut().as_reader().take(most + 1).read_to_end(&mut content).map_err(|error| lost(error.kind().to_string()))?;
            if content.len() as u64 > most { Err(Failure::new(413, "檔案太大")) } else { Ok(content) }
        };
        tokio::task::spawn_blocking(job).await.unwrap_or_else(|_| Err(Failure::new(0, "無法下載檔案")))
    }
}

fn message(mut params: Value, text: &str, markup: Option<&Value>) -> Value {
    params["text"] = text.chars().take(MAX_TEXT).collect::<String>().into();
    params["parse_mode"] = "HTML".into();
    params["link_preview_options"] = json!({ "is_disabled": true });
    if let Some(markup) = markup {
        params["reply_markup"] = markup.clone();
    }
    params
}
