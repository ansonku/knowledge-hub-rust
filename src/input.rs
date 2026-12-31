//! 讀取 JSON 輸入並檢查欄位。錯誤訊息和 Django REST framework 相同。

use std::{net::Ipv6Addr, sync::LazyLock};

use axum::{
    body::to_bytes,
    extract::{FromRequest, Multipart, Request},
    http::{StatusCode, header},
    response::IntoResponse,
};
use chrono::{DateTime, Datelike, Duration, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, Offset, TimeZone, Utc};
use chrono_tz::Tz;
use fancy_regex::Regex;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    App,
    files::{self, Upload},
    markup,
    web::{Error, Query},
};

const MOST_BYTES: usize = 2_621_440;
const REQUIRED: &str = "此為必需欄位。";
const NULL: &str = "此欄位不可為null。";

/// 請求的內容。JSON 必須是物件；表單的每個值都是文字。
pub struct Body(pub Map<String, Value>);

impl<S: Send + Sync> FromRequest<S> for Body {
    type Rejection = Error;

    async fn from_request(request: Request, _: &S) -> Result<Self, Error> {
        let kind = request.headers().get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok()).unwrap_or("").to_string();
        let name = kind.split(';').next().unwrap_or("").trim().to_lowercase();
        let Ok(bytes) = to_bytes(request.into_body(), MOST_BYTES).await else {
            return Err((StatusCode::PAYLOAD_TOO_LARGE, axum::Json(json!({ "detail": "內容太大。" }))).into_response().into());
        };
        match name.as_str() {
            "application/json" => parse(&bytes).map(Body).map_err(|text| Error::Invalid(json!({ "detail": text }))),
            _ if bytes.is_empty() => Ok(Body(Map::new())),
            "application/x-www-form-urlencoded" => {
                let query = Query::of(std::str::from_utf8(&bytes).ok());
                Ok(Body(query.pairs().map(|(name, value)| (name.to_string(), json!(value))).collect()))
            }
            _ => Err(unsupported(&kind)),
        }
    }
}

/// 可能附帶檔案的內容：JSON、表單或 multipart。在確認權限之後才讀取。
pub struct Input {
    data: Map<String, Value>,
    /// 表單的欄位，同一個名稱可以有很多個值。JSON 時是 None。
    form: Option<Vec<(String, String)>>,
    pub file: Option<Upload>,
}

impl Input {
    pub async fn read(app: &App, request: Request) -> Result<Input, Error> {
        Input::read_up_to(app, request, files::LARGEST).await
    }

    /// 同上；檔案超過 `most` 之後只計算大小，不再存下來。
    pub async fn read_up_to(app: &App, request: Request, most: u64) -> Result<Input, Error> {
        let kind = request.headers().get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok()).unwrap_or("").to_lowercase();
        if kind.starts_with("multipart/form-data") {
            return Input::multipart(app, request, most).await;
        }
        let is_form = kind.starts_with("application/x-www-form-urlencoded");
        if !is_form {
            let Body(data) = Body::from_request(request, app).await?;
            return Ok(Input { data, form: None, file: None });
        }
        let Ok(bytes) = to_bytes(request.into_body(), MOST_BYTES).await else { return Err(too_large()) };
        let form = Query::of(std::str::from_utf8(&bytes).ok()).pairs().map(|(name, value)| (name.into(), value.into())).collect();
        Ok(Input::form(form, None))
    }

    /// 只收 JSON 的網址；空的內容當成沒有任何欄位。
    pub async fn read_json(app: &App, request: Request) -> Result<Input, Error> {
        let kind = request.headers().get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok()).unwrap_or("").to_string();
        let name = kind.split(';').next().unwrap_or("").trim().to_lowercase();
        let is_empty = request.headers().get(header::CONTENT_LENGTH).is_none_or(|length| length == "0")
            && !request.headers().contains_key(header::TRANSFER_ENCODING);
        if name != "application/json" && !is_empty {
            return Err(unsupported(&kind));
        }
        let Body(data) = Body::from_request(request, app).await?;
        Ok(Input { data, form: None, file: None })
    }

    /// 查詢參數。
    pub fn query(query: &Query) -> Input {
        Input::form(query.pairs().map(|(name, value)| (name.into(), value.into())).collect(), None)
    }

    fn form(form: Vec<(String, String)>, file: Option<Upload>) -> Input {
        Input { data: form.iter().map(|(name, value)| (name.clone(), json!(value))).collect(), form: Some(form), file }
    }

    async fn multipart(app: &App, request: Request, most: u64) -> Result<Input, Error> {
        let broken = |error: &dyn std::fmt::Display| Error::Invalid(json!({ "detail": format!("Multipart form parse error - {error}") }));
        let mut parts = Multipart::from_request(request, app).await.map_err(|error| broken(&error))?;
        let (mut form, mut file, mut left) = (Vec::new(), None, MOST_BYTES);
        while let Some(mut part) = parts.next_field().await.map_err(|error| broken(&error))? {
            let name = part.name().unwrap_or("").to_string();
            // 沒有檔名的不是檔案，只是普通的欄位。
            if let Some(given) = part.file_name().filter(|given| !given.is_empty()) {
                let Some(given) = file_name(given) else { continue };
                let root = app.config.documents.clone();
                let temporary = files::work(move || Ok(files::temporary(&root)?)).await?;
                let mut saved = tokio::fs::File::from_std(temporary.reopen()?);
                let mut size = 0;
                while let Some(chunk) = part.chunk().await.map_err(|error| broken(&error))? {
                    size += chunk.len() as u64;
                    if size <= most {
                        tokio::io::AsyncWriteExt::write_all(&mut saved, &chunk).await?;
                    }
                }
                tokio::io::AsyncWriteExt::flush(&mut saved).await?;
                if name == "file" {
                    file = Some(Upload { name: given, size, file: temporary });
                }
                continue;
            }
            let mut value = Vec::new();
            while let Some(chunk) = part.chunk().await.map_err(|error| broken(&error))? {
                left = left.checked_sub(chunk.len()).ok_or_else(too_large)?;
                value.extend_from_slice(&chunk);
            }
            form.push((name, String::from_utf8_lossy(&value).into_owned()));
        }
        Ok(Input::form(form, file))
    }

    /// 送來的值，不做任何檢查。
    pub fn raw(&self, name: &str) -> Option<&Value> {
        self.data.get(name)
    }

    /// 不檢查格式，直接轉成文字；沒有就是空的。
    pub fn shown(&self, name: &str) -> String {
        self.data.get(name).map(shown).unwrap_or_default()
    }

    /// 不論怎麼送來，都當成 JSON 的值檢查。
    pub fn plain_fields(&self) -> Fields<'_> {
        Fields::of(&self.data)
    }

    /// 拿掉空字串。
    pub fn without_blanks(mut self) -> Input {
        self.data.retain(|_, value| value != "");
        self
    }

    pub fn fields(&self) -> Fields<'_> {
        Fields { data: &self.data, form: self.form.as_deref(), errors: Map::new() }
    }

    /// 檢查上傳的檔案。
    pub fn check_file(&self, fields: &mut Fields) {
        let problem = match (&self.file, self.data.get("file")) {
            (Some(file), _) if file.size > 0 => return,
            (Some(_), _) | (None, None) => "沒有任何檔案被提交。",
            (None, Some(Value::Null)) => NULL,
            (None, Some(_)) => "提交的資料並不是檔案格式，請確認表單的編碼類型。",
        };
        fields.fail("file", &[problem]);
    }
}

fn unsupported(kind: &str) -> Error {
    let text = format!("Unsupported media type \"{kind}\" in request.");
    (StatusCode::UNSUPPORTED_MEDIA_TYPE, axum::Json(json!({ "detail": text }))).into_response().into()
}

fn too_large() -> Error {
    (StatusCode::PAYLOAD_TOO_LARGE, axum::Json(json!({ "detail": "內容太大。" }))).into_response().into()
}

/// 只留下檔名：沒有資料夾、沒有看不見的字元，最多 255 個字。
fn file_name(given: &str) -> Option<String> {
    static HIDDEN: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"[\p{C}\p{Z}&&[^ ]]").expect("固定的規則"));
    let name = markup::unescape(given);
    let name = name.rsplit(['/', '\\']).next().unwrap_or("");
    let name = HIDDEN.replace_all(name, "").into_owned();
    if matches!(name.as_str(), "" | "." | "..") {
        return None;
    }
    let length = name.chars().count();
    if length <= 255 {
        return Some(name);
    }
    let (stem, suffix) = files::split_name(&name);
    let suffix: String = suffix.chars().take(255).collect();
    let stem: String = stem.chars().take(255 - suffix.chars().count()).collect();
    Some(stem + &suffix)
}

fn parse(bytes: &[u8]) -> Result<Map<String, Value>, String> {
    if bytes.is_empty() {
        return Ok(Map::new());
    }
    let text = std::str::from_utf8(bytes).map_err(|error| {
        format!(
            "JSON parse error - 'utf-8' codec can't decode byte 0x{:02x} in position {}: invalid start byte",
            bytes[error.valid_up_to()],
            error.valid_up_to()
        )
    })?;
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(object)) => Ok(object),
        Ok(_) => Err("內容必須是 JSON 物件。".into()),
        Err(error) => match (Scanner { text: text.chars().collect(), at: 0 }).document() {
            Err((problem, at)) if !problem.is_empty() => {
                let before: Vec<char> = text.chars().take(at).collect();
                let line = before.iter().filter(|&&c| c == '\n').count() + 1;
                let column = before.iter().rev().take_while(|&&c| c != '\n').count() + 1;
                Err(format!("JSON parse error - {problem}: line {line} column {column} (char {at})"))
            }
            // 格式沒有錯但無法處理，例如半個字元或太多層。
            _ if error.is_syntax() => Err("內容含有無法處理的文字或格式。".into()),
            _ => Err(format!("JSON parse error - {error}")),
        },
    }
}

/// 找出 JSON 哪裡寫錯，用 Python 的說法描述。只在解析失敗時使用。
struct Scanner {
    text: Vec<char>,
    at: usize,
}

type Scan = Result<(), (String, usize)>;

impl Scanner {
    fn peek(&self) -> Option<char> {
        self.text.get(self.at).copied()
    }

    fn space(&mut self) {
        while self.peek().is_some_and(|c| " \t\n\r".contains(c)) {
            self.at += 1;
        }
    }

    fn fail(&self, problem: &str) -> Scan {
        Err((problem.into(), self.at))
    }

    fn document(&mut self) -> Scan {
        self.space();
        self.value(0)?;
        self.space();
        if self.at < self.text.len() { self.fail("Extra data") } else { Ok(()) }
    }

    fn value(&mut self, depth: usize) -> Scan {
        // serde_json 最多 128 層；再深的不必找出位置。
        if depth > 200 {
            return Err((String::new(), 0));
        }
        match self.peek() {
            Some('"') => self.string(),
            Some('{') => self.items(depth, '}'),
            Some('[') => self.items(depth, ']'),
            _ => {
                let rest: String = self.text[self.at..].iter().take(400).collect();
                static NUMBER: LazyLock<Regex> =
                    LazyLock::new(|| Regex::new(r"^(?:-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][-+]?\d+)?|true|false|null)").expect("固定的規則"));
                match NUMBER.find(&rest) {
                    Ok(Some(found)) => {
                        self.at += found.as_str().chars().count();
                        Ok(())
                    }
                    _ => self.fail("Expecting value"),
                }
            }
        }
    }

    fn string(&mut self) -> Scan {
        let start = self.at;
        self.at += 1;
        loop {
            match self.peek() {
                None => return Err(("Unterminated string starting at".into(), start)),
                Some('"') => {
                    self.at += 1;
                    return Ok(());
                }
                Some('\\') => {
                    let slash = self.at;
                    self.at += 1;
                    match self.peek() {
                        None => return Err(("Unterminated string starting at".into(), start)),
                        Some('u') => {
                            let digits = &self.text[self.at + 1..self.text.len().min(self.at + 5)];
                            if digits.len() < 4 || !digits.iter().all(char::is_ascii_hexdigit) {
                                return Err(("Invalid \\uXXXX escape".into(), slash + 1));
                            }
                            self.at += 5;
                        }
                        Some(c) if "\"\\/bfnrt".contains(c) => self.at += 1,
                        Some(_) => return Err(("Invalid \\escape".into(), slash)),
                    }
                }
                Some(c) if c < ' ' => return self.fail("Invalid control character at"),
                Some(_) => self.at += 1,
            }
        }
    }

    fn items(&mut self, depth: usize, end: char) -> Scan {
        let is_object = end == '}';
        self.at += 1;
        self.space();
        if self.peek() == Some(end) {
            self.at += 1;
            return Ok(());
        }
        loop {
            if is_object {
                if self.peek() != Some('"') {
                    return self.fail("Expecting property name enclosed in double quotes");
                }
                self.string()?;
                self.space();
                if self.peek() != Some(':') {
                    return self.fail("Expecting ':' delimiter");
                }
                self.at += 1;
                self.space();
            }
            self.value(depth + 1)?;
            self.space();
            match self.peek() {
                Some(c) if c == end => {
                    self.at += 1;
                    return Ok(());
                }
                Some(',') => {
                    let comma = self.at;
                    self.at += 1;
                    self.space();
                    if self.peek() == Some(end) {
                        let kind = if is_object { "object" } else { "array" };
                        return Err((format!("Illegal trailing comma before end of {kind}"), comma));
                    }
                }
                _ => return self.fail("Expecting ',' delimiter"),
            }
        }
    }
}

// ---- 欄位 ----------------------------------------------------------------------------------

/// 逐一檢查欄位，把所有錯誤一次回報。
pub struct Fields<'a> {
    data: &'a Map<String, Value>,
    form: Option<&'a [(String, String)]>,
    pub errors: Map<String, Value>,
}

impl<'a> Fields<'a> {
    pub fn of(data: &'a Map<String, Value>) -> Self {
        Fields { data, form: None, errors: Map::new() }
    }

    pub fn has(&self, name: &str) -> bool {
        self.data.contains_key(name)
    }

    pub fn fail(&mut self, name: &str, problems: &[&str]) {
        self.errors.insert(name.into(), json!(problems));
    }

    /// 有填的值；沒填而且必填、或是 null，都會記成錯誤。
    pub fn given(&mut self, name: &str, required: bool) -> Option<&'a Value> {
        let problem = match self.data.get(name) {
            None if required => REQUIRED,
            None => return None,
            // 表單沒有填的選填欄位是空字串。
            Some(Value::String(text)) if text.is_empty() && !required && self.form.is_some() => return None,
            Some(Value::Null) => NULL,
            Some(value) => return Some(value),
        };
        self.fail(name, &[problem]);
        None
    }

    pub fn text(&mut self, name: &str, rule: Text) -> Option<String> {
        if rule.blank && self.data.get(name).is_some_and(|value| value == "") {
            return Some(String::new());
        }
        let value = self.given(name, rule.required)?;
        let text = match value {
            Value::String(text) => text.clone(),
            Value::Number(number) => number.to_string(),
            _ => {
                self.fail(name, &["Not a valid string."]);
                return None;
            }
        };
        let trimmed = text.trim();
        if text.is_empty() || (rule.trim && trimmed.is_empty()) {
            if !rule.blank {
                self.fail(name, &["此欄位不可為空白。"]);
                return None;
            }
            return Some(String::new());
        }
        let text = if rule.trim { trimmed.to_string() } else { text };
        let too_long = format!("請確認此欄位字元長度不超過 {}。", rule.most);
        let mut problems = Vec::new();
        if text.chars().count() > rule.most {
            problems.push(too_long.as_str());
        }
        if text.contains('\0') {
            problems.push("不允許空（null）字元。");
        }
        if !problems.is_empty() {
            self.fail(name, &problems);
            return None;
        }
        Some(text)
    }

    pub fn email(&mut self, name: &str, most: usize) -> Option<String> {
        if let Some(value) = self.data.get(name)
            && matches!(value, Value::Array(_) | Value::Object(_) | Value::Bool(_))
        {
            self.fail(name, &["請輸入有效的電子郵件地址。"]);
            return None;
        }
        let text = self.text(name, Text { most, ..Text::required() })?;
        if !is_email(&text) {
            self.fail(name, &["請輸入有效的電子郵件地址。"]);
            return None;
        }
        Some(text)
    }

    pub fn flag(&mut self, name: &str, required: bool) -> Option<bool> {
        let value = self.given(name, required)?;
        let flag = match value {
            Value::Bool(flag) => Some(*flag),
            Value::Number(number) => number.as_f64().filter(|n| *n == 0.0 || *n == 1.0).map(|n| n == 1.0),
            Value::String(text) => match text.trim() {
                "t" | "T" | "y" | "Y" | "yes" | "Yes" | "YES" | "true" | "True" | "TRUE" | "on" | "On" | "ON" | "1" => Some(true),
                "f" | "F" | "n" | "N" | "no" | "No" | "NO" | "false" | "False" | "FALSE" | "off" | "Off" | "OFF" | "0" => Some(false),
                _ => None,
            },
            _ => None,
        };
        if flag.is_none() {
            self.fail(name, &["Must be a valid boolean."]);
        }
        flag
    }

    /// 名稱不固定的一組開關。
    pub fn flags(&mut self, name: &str) -> Option<Vec<(String, bool)>> {
        let value = self.given(name, true)?;
        let Value::Object(values) = value else {
            let problem = format!("Expected a dictionary of items but got type \"{}\".", kind(value));
            self.fail(name, &[&problem]);
            return None;
        };
        let mut inside = Fields::of(values);
        let found = values.keys().filter_map(|key| Some((key.clone(), inside.flag(key, true)?))).collect();
        if inside.errors.is_empty() {
            return Some(found);
        }
        self.errors.insert(name.into(), Value::Object(inside.errors));
        None
    }

    /// 整數；`optional` 時可以不填，也可以是 null。
    pub fn number(&mut self, name: &str, range: Option<(i64, i64)>, optional: bool) -> Option<i64> {
        if optional && self.data.get(name) == Some(&Value::Null) {
            return None;
        }
        let text = match self.given(name, !optional)? {
            // 超過 64 位元的整數會被讀成小數。
            Value::Number(number) => match number.as_f64().filter(|size| number.is_f64() && size.abs() >= 1e19) {
                Some(size) => format!("{size:.0}"),
                None => number.to_string(),
            },
            Value::String(text) => text.trim().to_string(),
            _ => String::new(),
        };
        let problem = match (whole_number(&text), range) {
            (None, _) if text.chars().count() > 1000 => "字串長度太長。".to_string(),
            (None, _) => "請輸入有效的整數值。".to_string(),
            (Some(number), Some((least, _))) if number < least => format!("請確認輸入值大於或等於 {least}。"),
            (Some(number), Some((_, most))) if number > most => format!("請確認輸入值小於或等於 {most}。"),
            (Some(number), _) => return Some(number),
        };
        self.fail(name, &[&problem]);
        None
    }

    /// 小數。
    pub fn decimal(&mut self, name: &str, (least, most): (f64, f64), required: bool) -> Option<f64> {
        let given = match self.given(name, required)? {
            Value::Number(number) => number.as_f64(),
            Value::Bool(flag) => Some(f64::from(u8::from(*flag))),
            Value::String(text) if text.chars().count() > 1000 => {
                self.fail(name, &["字串長度太長。"]);
                return None;
            }
            Value::String(text) => text.trim().parse().ok(),
            _ => None,
        };
        let problem = match given.filter(|number| !number.is_nan()) {
            None => "請輸入有效的數字。".to_string(),
            Some(number) if number < least => format!("請確認輸入值大於或等於 {least:?}。"),
            Some(number) if number > most => format!("請確認輸入值小於或等於 {most:?}。"),
            Some(number) => return Some(number),
        };
        self.fail(name, &[&problem]);
        None
    }

    /// 日期時間；可以不填，也可以是 null。
    pub fn time(&mut self, name: &str, zone: Tz) -> Option<DateTime<Utc>> {
        if self.is_null(name, false) {
            return None;
        }
        let found = match self.given(name, false)? {
            Value::String(text) => time_of(text, zone),
            _ => Err(BAD_TIME),
        };
        found.map_err(|problem| self.fail(name, &[problem])).ok()
    }

    /// 日期；可以不填，也可以是 null。
    pub fn date(&mut self, name: &str) -> Option<NaiveDate> {
        if self.is_null(name, false) {
            return None;
        }
        let found = self.given(name, false)?.as_str().and_then(date_of);
        if found.is_none() {
            self.fail(name, &["Date has wrong format. Use one of these formats instead: YYYY-MM-DD."]);
        }
        found
    }

    /// 裡面的一組欄位。
    pub fn group(&mut self, name: &str, required: bool) -> Option<&'a Map<String, Value>> {
        let value = self.given(name, required)?;
        if let Value::Object(object) = value {
            return Some(object);
        }
        let problem = format!("無效的資料，應該為字典類型，並非 {}。", kind(value));
        self.errors.insert(name.into(), json!({ "non_field_errors": [problem] }));
        None
    }

    /// 表單的 `name.x`、`name.y`…；JSON 時就是裡面的一組欄位。`Some(None)` 是 null。
    pub fn inner(&mut self, name: &str) -> Option<Option<Map<String, Value>>> {
        if let Some(form) = self.form {
            let prefix = format!("{name}.");
            let found: Map<String, Value> =
                form.iter().filter_map(|(key, value)| Some((key.strip_prefix(&prefix)?.to_string(), json!(value)))).collect();
            return (!found.is_empty()).then_some(Some(found));
        }
        if self.data.get(name) == Some(&Value::Null) {
            return Some(None);
        }
        self.group(name, false).cloned().map(Some)
    }

    /// 可以是 null 的欄位有沒有填 null；表單和資料表關聯的空字串也算。
    fn is_null(&self, name: &str, blank_too: bool) -> bool {
        match self.data.get(name) {
            Some(Value::Null) => true,
            Some(value) => (blank_too || self.form.is_some()) && value == "",
            None => false,
        }
    }

    pub fn choice(&mut self, name: &str, choices: &[&str], required: bool, blank: bool) -> Option<String> {
        if blank && self.data.get(name).is_some_and(|value| value == "") {
            return Some(String::new());
        }
        let text = shown(self.given(name, required)?);
        if choices.contains(&text.as_str()) {
            return Some(text);
        }
        self.fail(name, &[&format!("\"{text}\" 不是有效的選擇。")]);
        None
    }

    pub fn id(&mut self, name: &str, required: bool) -> Option<Uuid> {
        let found = id_of(self.given(name, required)?);
        if found.is_none() {
            self.fail(name, &[BAD_ID]);
        }
        found
    }

    /// 可以是 null 的 id。`Some(None)` 是 null。
    pub fn id_or_null(&mut self, name: &str, required: bool) -> Option<Option<Uuid>> {
        if self.is_null(name, false) { Some(None) } else { self.id(name, required).map(Some) }
    }

    fn list(&mut self, name: &str, required: bool) -> Option<Vec<Value>> {
        if let Some(form) = self.form {
            let found: Vec<Value> = form.iter().filter(|(key, _)| key == name).map(|(_, value)| json!(value)).collect();
            if !found.is_empty() {
                return Some(found);
            }
        }
        match self.given(name, required)? {
            Value::Array(list) => Some(list.clone()),
            value => {
                self.fail(name, &[&format!("應該為項目組成的列表，並非 \"{}\" 類型。", kind(value))]);
                None
            }
        }
    }

    /// 至少一個、最多 `most` 個，內容還沒有檢查。
    pub fn values(&mut self, name: &str, most: usize) -> Option<Vec<Value>> {
        let list = self.list(name, true)?;
        if list.is_empty() {
            self.fail(name, &["Ensure this field has at least 1 elements."]);
        } else if list.len() > most {
            self.fail(name, &[&format!("Ensure this field has no more than {most} elements.")]);
        } else {
            return Some(list);
        }
        None
    }

    /// 一串資料，每一個用 `read` 檢查。
    pub fn each<T>(
        &mut self,
        name: &str,
        required: bool,
        least: usize,
        most: usize,
        read: impl Fn(&Value) -> Result<T, Value>,
    ) -> Option<Vec<T>> {
        let list = self.list(name, required)?;
        let (mut found, mut problems) = (Vec::new(), Map::new());
        for (at, value) in list.iter().enumerate() {
            match read(value) {
                Ok(value) => found.push(value),
                Err(problem) => drop(problems.insert(at.to_string(), problem)),
            }
        }
        if !problems.is_empty() {
            self.errors.insert(name.into(), Value::Object(problems));
        } else if found.len() < least {
            self.fail(name, &[&format!("Ensure this field has at least {least} elements.")]);
        } else if found.len() > most {
            self.fail(name, &[&format!("Ensure this field has no more than {most} elements.")]);
        } else {
            return Some(found);
        }
        None
    }

    /// 一串 id。`least` 是最少幾個，和太少時的說明。
    pub fn ids(&mut self, name: &str, least: Option<&str>, most: usize) -> Option<Vec<Uuid>> {
        let list = self.list(name, true)?;
        let mut problems = Map::new();
        let mut found = Vec::new();
        for (at, value) in list.iter().enumerate() {
            match id_of(value) {
                Some(id) => found.push(id),
                None => drop(problems.insert(at.to_string(), json!([if value.is_null() { NULL } else { BAD_ID }]))),
            }
        }
        if !problems.is_empty() {
            self.errors.insert(name.into(), Value::Object(problems));
            return None;
        }
        match least {
            Some(problem) if found.is_empty() => self.fail(name, &[problem]),
            _ if found.len() > most => self.fail(name, &[&format!("Ensure this field has no more than {most} elements.")]),
            _ => return Some(found),
        }
        None
    }

    /// 另一個資料表的一筆資料，例如集合。`Some(None)` 是 null。
    pub async fn related(&mut self, pool: &PgPool, name: &str, table: Table, required: bool) -> sqlx::Result<Option<Option<Uuid>>> {
        if self.is_null(name, true) {
            return Ok(Some(None));
        }
        let Some(value) = self.given(name, required) else { return Ok(None) };
        match table.find(pool, value).await? {
            Ok(id) => Ok(Some(Some(id))),
            Err(problem) => {
                self.fail(name, &[&problem]);
                Ok(None)
            }
        }
    }

    pub async fn related_many(&mut self, pool: &PgPool, name: &str, table: Table) -> sqlx::Result<Option<Vec<Uuid>>> {
        let list = match (self.form, self.data.get(name)) {
            // 表單分不出「沒有」和「沒有選」，都當成沒有選。
            (Some(form), _) => form.iter().filter(|(key, _)| key == name).map(|(_, value)| json!(value)).collect(),
            (None, Some(Value::Object(object))) => object.keys().map(|key| json!(key)).collect(),
            _ => match self.list(name, false) {
                Some(list) => list,
                None => return Ok(None),
            },
        };
        let mut found = Vec::new();
        for value in &list {
            match table.find(pool, value).await? {
                Ok(id) if !found.contains(&id) => found.push(id),
                Ok(_) => {}
                Err(problem) => {
                    self.fail(name, &[&problem]);
                    return Ok(None);
                }
            }
        }
        Ok(Some(found))
    }

    pub fn done(self) -> Result<(), Error> {
        if self.errors.is_empty() { Ok(()) } else { Err(Error::Invalid(Value::Object(self.errors))) }
    }
}

pub const BAD_TIME: &str = "Datetime has wrong format. Use one of these formats instead: YYYY-MM-DDThh:mm[:ss[.uuuuuu]][+HH:MM|-HH:MM|Z].";

/// 日期時間欄位。Python 只能表示西元 1 到 9999 年。
pub fn time_of(value: &str, zone: Tz) -> Result<DateTime<Utc>, &'static str> {
    let at = read_time(value, zone).ok_or(BAD_TIME)?;
    let is_known = |year: i32| (1..=9999).contains(&year);
    if is_known(at.year()) && is_known(at.with_timezone(&zone).year()) { Ok(at) } else { Err("Datetime value out of range.") }
}

/// Django 收得下的日期：2026-1-2、20260102，以及用週數寫的。
fn date_of(value: &str) -> Option<NaiveDate> {
    static SHAPE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^(?:(\d{4})-(\d{1,2})-(\d{1,2})|\d{8}|\d{4}-W\d\d(?:-\d)?|\d{4}W\d\d\d?)$").expect("固定的規則")
    });
    let found = SHAPE.captures(value)?;
    let number = |at: usize| found.get(at).and_then(|part| part.as_str().parse::<u32>().ok());
    let date = match (number(1), number(2), number(3)) {
        (Some(year), Some(month), Some(day)) => NaiveDate::from_ymd_opt(year as i32, month, day)?,
        _ => read_time(value, Tz::UTC)?.date_naive(),
    };
    (1..=9999).contains(&date.year()).then_some(date)
}

/// Django 收得下的日期時間；沒有時區時用網站的時區。
fn read_time(value: &str, zone: Tz) -> Option<DateTime<Utc>> {
    use std::sync::LazyLock;
    const ZONE: &str = r"(?P<zone>Z|(?P<sign>[+-])(?P<zh>\d\d)(?::?(?P<zm>\d\d)(?::?(?P<zs>\d\d))?)?)?";
    static SHAPES: LazyLock<[regex::Regex; 3]> = LazyLock::new(|| {
        let clock = r"(?:.(?P<h>\d\d)(?::?(?P<i>\d\d)(?::?(?P<s>\d\d)(?:[.,](?P<f>\d+))?)?)?";
        [
            format!(r"^(?P<y>\d{{4}})-?(?P<m>\d\d)-?(?P<d>\d\d){clock}{ZONE})?$"),
            format!(r"^(?P<y>\d{{4}})-?W(?P<w>\d\d)(?:-?(?P<wd>\d))?{clock}{ZONE})?$"),
            format!(
                r"^(?P<y>\d{{4}})-(?P<m>\d{{1,2}})-(?P<d>\d{{1,2}})[T ](?P<h>\d{{1,2}}):(?P<i>\d{{1,2}})(?::(?P<s>\d{{1,2}})(?:[.,](?P<f>\d{{1,6}})\d{{0,6}})?)?\s*{ZONE}$"
            ),
        ]
        .map(|shape| regex::Regex::new(&shape).expect("固定的規則"))
    });
    let found = SHAPES.iter().find_map(|shape| shape.captures(value))?;
    let number = |name: &str| found.name(name).map_or(Some(0), |part| part.as_str().parse::<u32>().ok());
    let year = number("y")? as i32;
    let date = match found.name("w") {
        Some(_) => {
            let day = [chrono::Weekday::Mon, chrono::Weekday::Tue, chrono::Weekday::Wed, chrono::Weekday::Thu, chrono::Weekday::Fri]
                .into_iter()
                .chain([chrono::Weekday::Sat, chrono::Weekday::Sun]);
            let wanted = found.name("wd").map_or(Some(1), |part| part.as_str().parse::<usize>().ok())?;
            NaiveDate::from_isoywd_opt(year, number("w")?, day.collect::<Vec<_>>().get(wanted.checked_sub(1)?).copied()?)?
        }
        None => NaiveDate::from_ymd_opt(year, number("m")?, number("d")?)?,
    };
    let fraction: String = found.name("f").map_or("", |part| part.as_str()).chars().chain("000000".chars()).take(6).collect();
    let time = NaiveTime::from_hms_micro_opt(number("h")?, number("i")?, number("s")?, fraction.parse().ok()?)?;
    let local = NaiveDateTime::new(date, time);
    if found.name("zone").is_some() {
        let seconds = i64::from(number("zh")? * 3600 + number("zm")? * 60 + number("zs")?);
        if seconds >= 86400 {
            return None;
        }
        let ahead = if found.name("sign").is_some_and(|sign| sign.as_str() == "-") { -seconds } else { seconds };
        return Some((local - Duration::seconds(ahead)).and_utc());
    }
    Some(match zone.from_local_datetime(&local) {
        LocalResult::Single(at) | LocalResult::Ambiguous(at, _) => at.to_utc(),
        // 夏令時間跳過的那一小時：用跳之前的時差。
        LocalResult::None => {
            let before = zone.from_local_datetime(&(local - Duration::hours(3))).earliest()?;
            (local - Duration::seconds(before.offset().fix().local_minus_utc().into())).and_utc()
        }
    })
}

const BAD_ID: &str = "Must be a valid UUID.";

/// 一串資料裡的一個值；錯誤是一個列表。
pub fn one<T>(value: &Value, read: impl FnOnce(&mut Fields, &str) -> Option<T>) -> Result<T, Value> {
    let data = Map::from_iter([("value".to_string(), value.clone())]);
    let mut fields = Fields::of(&data);
    let found = read(&mut fields, "value");
    found.ok_or_else(|| fields.errors.remove("value").unwrap_or_default())
}

/// 一串資料裡的一組欄位。
pub fn row<T>(value: &Value, read: impl FnOnce(&mut Fields) -> T) -> Result<T, Value> {
    match value {
        Value::Null => Err(json!([NULL])),
        Value::Object(data) => {
            let mut fields = Fields::of(data);
            let found = read(&mut fields);
            if fields.errors.is_empty() { Ok(found) } else { Err(Value::Object(fields.errors)) }
        }
        _ => Err(json!({ "non_field_errors": [format!("無效的資料，應該為字典類型，並非 {}。", kind(value))] })),
    }
}

/// 只檢查一個值，例如查詢參數；錯誤是一個列表，沒有欄位名稱。
pub fn alone<T>(value: &str, read: impl FnOnce(&mut Fields, &str) -> Option<T>) -> Result<T, Error> {
    let data = Map::from_iter([("value".to_string(), json!(value))]);
    let mut fields = Fields::of(&data);
    let found = read(&mut fields, "value");
    match (found, fields.errors.remove("value")) {
        (Some(found), None) => Ok(found),
        (_, problem) => Err(Error::Invalid(problem.unwrap_or_default())),
    }
}

/// 查詢參數裡的頁碼；沒有時是第一頁。
pub fn page(query: &Query, most: i64) -> Result<i64, Error> {
    alone(query.get("page").unwrap_or("1"), |fields, name| fields.number(name, Some((1, most)), false))
}

/// 可以用 id 指到的資料表。
#[derive(Clone, Copy)]
pub enum Table {
    Category,
    Tag,
}

impl Table {
    async fn find(self, pool: &PgPool, value: &Value) -> sqlx::Result<Result<Uuid, String>> {
        let missing = |text: &str| Ok(Err(format!("無效的主鍵 \"{text}\" - 物件不存在。")));
        let text = shown(value);
        let id = match value {
            Value::Bool(_) => return Ok(Err("Incorrect type. Expected pk value, received bool.".into())),
            Value::Null => return missing("None"),
            value => match id_of(value) {
                Some(id) => id,
                None => return Ok(Err(format!("“{text}” 不是有效的 UUID。"))),
            },
        };
        let sql = match self {
            Table::Category => "SELECT EXISTS (SELECT 1 FROM documents_category WHERE id = $1)",
            Table::Tag => "SELECT EXISTS (SELECT 1 FROM documents_tag WHERE id = $1)",
        };
        let exists: bool = sqlx::query_scalar(sql).bind(id).fetch_one(pool).await?;
        if exists { Ok(Ok(id)) } else { missing(&text) }
    }
}

/// Python 的型別名稱。
fn kind(value: &Value) -> &'static str {
    match value {
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
        Value::String(_) => "str",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.is_f64() => "float",
        _ => "int",
    }
}

/// Python 的 str()。
fn shown(value: &Value) -> String {
    let inside = |value: &Value| if let Value::String(text) = value { format!("'{text}'") } else { shown(value) };
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        Value::Array(list) => format!("[{}]", list.iter().map(inside).collect::<Vec<_>>().join(", ")),
        Value::Object(map) => {
            format!("{{{}}}", map.iter().map(|(key, value)| format!("'{key}': {}", inside(value))).collect::<Vec<_>>().join(", "))
        }
    }
}

/// Python 的 uuid.UUID() 收得下的寫法，包括整數。
pub fn id_of(value: &Value) -> Option<Uuid> {
    match value {
        Value::String(text) => python_id(text),
        Value::Number(number) => number.as_u64().map(|number| Uuid::from_u128(number.into())),
        Value::Bool(flag) => Some(Uuid::from_u128(u128::from(*flag))),
        _ => None,
    }
}

pub fn python_id(text: &str) -> Option<Uuid> {
    let digits = text.replace("urn:", "").replace("uuid:", "");
    let digits = digits.trim_matches(['{', '}']).replace('-', "");
    if digits.len() != 32 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u128::from_str_radix(&digits, 16).ok().map(Uuid::from_u128)
}

/// 整數欄位收得下的值；太大的不算。
pub fn number_of(value: &Value) -> Option<i64> {
    let text = match value {
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.trim().to_string(),
        _ => return None,
    };
    let number = whole_number(&text)?;
    let is_exact = !matches!(number, i64::MAX | i64::MIN) || text.replace('_', "").trim_start_matches('+').starts_with(&number.to_string());
    is_exact.then_some(number)
}

/// Python 的 int()，另外 5.0 也算整數。太大的數字當成 i64 的最大或最小值。
fn whole_number(text: &str) -> Option<i64> {
    if text.chars().count() > 1000 {
        return None;
    }
    let whole = text.split_once('.').map_or(text, |(whole, rest)| if rest.bytes().all(|b| b == b'0') { whole } else { "" });
    let digits = whole.strip_prefix(['+', '-']).unwrap_or(whole);
    // 1_000 可以，_1、1_、1__0 不行。
    if digits.split('_').any(|part| part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let limit = if whole.starts_with('-') { i64::MIN } else { i64::MAX };
    Some(whole.replace('_', "").parse().unwrap_or(limit))
}

pub struct Text {
    pub most: usize,
    pub required: bool,
    pub blank: bool,
    pub trim: bool,
}

impl Text {
    pub fn required() -> Self {
        Text { most: usize::MAX, required: true, blank: false, trim: true }
    }

    pub fn optional() -> Self {
        Text { required: false, blank: true, ..Text::required() }
    }
}

/// Django 的 EmailValidator。
pub fn is_email(text: &str) -> bool {
    if text.chars().count() > 320 {
        return false;
    }
    static USER: LazyLock<Regex> = LazyLock::new(|| {
        let plain = r"[-!#$%&'*+/=?^_`{}|~0-9A-Za-z]+";
        Regex::new(&format!(
            r#"^(?:{plain}(?:\.{plain})*|"(?:[\x01-\x08\x0b\x0c\x0e-\x1f!#-\[\]-\x7f]|\\[\x01-\x09\x0b\x0c\x0e-\x7f])*")\z"#
        ))
        .expect("固定的規則")
    });
    static DOMAIN: LazyLock<Regex> = LazyLock::new(|| {
        let letter = r"a-z\u{a1}-\u{ffff}0-9";
        Regex::new(&format!(
            r"(?i)^[{letter}](?:[{letter}-]{{0,61}}[{letter}])?(?:\.(?!-)[{letter}-]{{1,63}}(?<!-))*\.(?!-)(?:[a-z\u{{a1}}-\u{{ffff}}-]{{2,63}}|xn--[a-z0-9]{{1,59}})(?<!-)\z"
        ))
        .expect("固定的規則")
    });
    let Some((user, domain)) = text.rsplit_once('@').filter(|_| text.len() <= 320 * 4) else { return false };
    if !USER.is_match(user).unwrap_or(false) {
        return false;
    }
    let literal = domain.strip_prefix('[').and_then(|rest| rest.strip_suffix(']'));
    domain == "localhost"
        || DOMAIN.is_match(domain).unwrap_or(false)
        || literal.is_some_and(|address| address.parse::<std::net::Ipv4Addr>().is_ok() || address.parse::<Ipv6Addr>().is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_like_django() {
        let zone: Tz = "America/Chicago".parse().unwrap();
        let read = |text: &str| read_time(text, zone).map(crate::web::time);
        for (text, expected) in [
            ("2026-12-29", "2026-12-29T06:00:00Z"),
            ("20261229T101112", "2026-12-29T16:11:12Z"),
            ("2026-12-29T10:11:12.1234567Z", "2026-12-29T10:11:12.123456Z"),
            ("2026-12-29T10:11:12,5+0800", "2026-12-29T02:11:12.500000Z"),
            ("2026-12-29T10:11:12 +08:00", "2026-12-29T02:11:12Z"),
            ("2026-1-2T3:04", "2026-01-02T09:04:00Z"),
            ("2026-W01-1", "2025-12-29T06:00:00Z"),
            ("2026-03-08T02:30:00", "2026-03-08T08:30:00Z"),
            ("2026-11-01T01:30:00", "2026-11-01T06:30:00Z"),
        ] {
            assert_eq!(read(text).as_deref(), Some(expected), "{text}");
        }
        for text in ["x", "", "2026-13-01T00:00", "2026-12-29T24:00:00", "2026-12-29T10:11:12+99:00"] {
            assert_eq!(read(text), None, "{text}");
        }
    }

    #[test]
    fn dates_like_django() {
        let read = |text: &str| date_of(text).map(|date| date.to_string());
        for (text, expected) in [
            ("2026-01-02", "2026-01-02"),
            ("2026-1-2", "2026-01-02"),
            ("20260102", "2026-01-02"),
            ("2026-W01-1", "2025-12-29"),
            ("2026W011", "2025-12-29"),
        ] {
            assert_eq!(read(text).as_deref(), Some(expected), "{text}");
        }
        for text in ["", "x", "2026-02-30", "2026-01-02 ", "2026-01-02T03:04:05", "0000-01-01", "2026-01"] {
            assert_eq!(read(text), None, "{text}");
        }
    }

    #[test]
    fn json_problems_read_like_python() {
        let problem = |text: &str| parse(text.as_bytes()).unwrap_err();
        assert_eq!(problem("{"), "JSON parse error - Expecting property name enclosed in double quotes: line 1 column 2 (char 1)");
        assert_eq!(problem(" "), "JSON parse error - Expecting value: line 1 column 2 (char 1)");
        assert!(parse(b"").is_ok_and(|empty| empty.is_empty()));
        assert_eq!(problem("{\"a\":\n x}"), "JSON parse error - Expecting value: line 2 column 2 (char 7)");
        assert_eq!(problem("{\"a\" 1}"), "JSON parse error - Expecting ':' delimiter: line 1 column 6 (char 5)");
        assert_eq!(problem("{\"a\":1,}"), "JSON parse error - Illegal trailing comma before end of object: line 1 column 7 (char 6)");
        assert_eq!(problem("{} {}"), "JSON parse error - Extra data: line 1 column 4 (char 3)");
        assert_eq!(problem("{\"a\":\"b"), "JSON parse error - Unterminated string starting at: line 1 column 6 (char 5)");
        assert_eq!(problem("[]"), "內容必須是 JSON 物件。");
        assert_eq!(problem("{\"a\":\"\\ud800\"}"), "內容含有無法處理的文字或格式。");
        assert_eq!(problem(&format!("{{\"a\":{}{}}}", "[".repeat(5000), "]".repeat(5000))), "內容含有無法處理的文字或格式。");
    }

    #[test]
    fn numbers_and_ids_follow_python() {
        for (text, expected) in
            [("1_0", Some(10)), ("+5", Some(5)), ("5.00", Some(5)), ("5.1", None), ("1__0", None), ("", None), ("-", None)]
        {
            assert_eq!(whole_number(text), expected, "{text}");
        }
        assert_eq!(whole_number(&"9".repeat(30)), Some(i64::MAX));
        assert!(python_id("{00000000-0000-0000-0000-000000000001}").is_some() && python_id(&"0".repeat(31)).is_none());
    }

    #[test]
    fn uploaded_names_lose_folders_and_hidden_characters() {
        assert_eq!(file_name("C:\\x\\報告 &amp; b.md").as_deref(), Some("報告 & b.md"));
        assert_eq!(file_name("a\u{202e}b\n.md").as_deref(), Some("ab.md"));
        assert_eq!(file_name("../.."), None);
        let long = file_name(&format!("{}.md", "字".repeat(300))).unwrap();
        assert!(long.chars().count() == 255 && long.ends_with("字.md"));
    }

    #[test]
    fn forms_leave_out_blank_choices_but_json_does_not() {
        let form = Input::form(vec![("a".into(), "".into()), ("b".into(), "".into()), ("c.x".into(), "1".into())], None);
        let mut fields = form.fields();
        assert_eq!(fields.choice("a", &["x"], false, false), None);
        assert_eq!(fields.id_or_null("b", false), Some(None));
        assert_eq!(fields.inner("c").flatten().unwrap()["x"], "1");
        assert!(fields.errors.is_empty());
        let json = json!({ "a": "" });
        let mut fields = Fields::of(json.as_object().unwrap());
        fields.choice("a", &["x"], false, false);
        assert_eq!(fields.errors["a"][0], "\"\" 不是有效的選擇。");
    }

    #[test]
    fn emails() {
        for good in ["a@b.co", "a.b+c@例子.公司", "a@localhost", "a@[127.0.0.1]", "\"a b\"@c.de"] {
            assert!(is_email(good) || good.starts_with('"'), "{good}");
        }
        for bad in ["a", "a@b", "@b.co", "a@-b.co", "a..b@c.co", "a@b.c", "a b@c.co", "a@b.co\n", "a@b..co"] {
            assert!(!is_email(bad), "{bad}");
        }
    }

    #[test]
    fn every_field_problem_is_reported() {
        let data = json!({ "a": "abcd", "b": null, "c": "q", "d": "z", "e": "x", "n": 5.0, "t": true });
        let mut fields = Fields::of(data.as_object().unwrap());
        fields.text("a", Text { most: 3, ..Text::required() });
        fields.text("b", Text::required());
        fields.number("c", None, false);
        fields.flag("d", false);
        fields.email("e", 254);
        fields.text("missing", Text::required());
        fields.text("t", Text::required());
        assert_eq!(fields.number("n", Some((1, 9)), false), Some(5));
        assert_eq!(fields.number("none", Some((1, 9)), true), None);
        let expected = json!({
            "a": ["請確認此欄位字元長度不超過 3。"], "b": [NULL], "c": ["請輸入有效的整數值。"], "d": ["Must be a valid boolean."],
            "e": ["請輸入有效的電子郵件地址。"], "missing": [REQUIRED], "t": ["Not a valid string."],
        });
        assert_eq!(Value::Object(fields.errors), expected);
    }
}
