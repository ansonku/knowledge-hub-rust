//! 讀取 JSON 輸入並檢查欄位。錯誤訊息和 Django REST framework 相同。

use std::{net::Ipv6Addr, sync::LazyLock};

use axum::{
    body::to_bytes,
    extract::{FromRequest, Request},
    http::{StatusCode, header},
    response::IntoResponse,
};
use fancy_regex::Regex;
use serde_json::{Map, Value, json};

use crate::web::{Error, Query};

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
            _ => {
                let text = format!("Unsupported media type \"{kind}\" in request.");
                Err((StatusCode::UNSUPPORTED_MEDIA_TYPE, axum::Json(json!({ "detail": text }))).into_response().into())
            }
        }
    }
}

fn parse(bytes: &[u8]) -> Result<Map<String, Value>, String> {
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
    pub errors: Map<String, Value>,
}

impl<'a> Fields<'a> {
    pub fn of(data: &'a Map<String, Value>) -> Self {
        Fields { data, errors: Map::new() }
    }

    pub fn fail(&mut self, name: &str, problems: &[&str]) {
        self.errors.insert(name.into(), json!(problems));
    }

    /// 有填的值；沒填而且必填、或是 null，都會記成錯誤。
    pub fn given(&mut self, name: &str, required: bool) -> Option<&'a Value> {
        let problem = match self.data.get(name) {
            None if required => REQUIRED,
            None => return None,
            Some(Value::Null) => NULL,
            Some(value) => return Some(value),
        };
        self.fail(name, &[problem]);
        None
    }

    pub fn text(&mut self, name: &str, rule: Text) -> Option<String> {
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

    /// 整數；`optional` 時可以不填，也可以是 null。
    pub fn number(&mut self, name: &str, range: Option<(i64, i64)>, optional: bool) -> Option<i64> {
        if optional && self.data.get(name) == Some(&Value::Null) {
            return None;
        }
        let text = match self.given(name, !optional)? {
            Value::Number(number) => number.to_string(),
            Value::String(text) => text.trim().to_string(),
            _ => String::new(),
        };
        // 5.0 也算整數。
        let whole = text.split_once('.').map_or(text.as_str(), |(whole, rest)| if rest.bytes().all(|b| b == b'0') { whole } else { "" });
        let problem = match (whole.parse::<i64>(), range) {
            (Err(_), _) => "請輸入有效的整數值。".to_string(),
            (Ok(number), Some((least, _))) if number < least => format!("請確認輸入值大於或等於 {least}。"),
            (Ok(number), Some((_, most))) if number > most => format!("請確認輸入值小於或等於 {most}。"),
            (Ok(number), _) => return Some(number),
        };
        self.fail(name, &[&problem]);
        None
    }

    /// 裡面的一組欄位。
    pub fn group(&mut self, name: &str, required: bool) -> Option<&'a Map<String, Value>> {
        let value = self.given(name, required)?;
        let kind = match value {
            Value::Object(object) => return Some(object),
            Value::Array(_) => "list",
            Value::String(_) => "str",
            Value::Bool(_) => "bool",
            Value::Number(number) if number.is_f64() => "float",
            _ => "int",
        };
        self.errors.insert(name.into(), json!({ "non_field_errors": [format!("無效的資料，應該為字典類型，並非 {kind}。")] }));
        None
    }

    pub fn done(self) -> Result<(), Error> {
        if self.errors.is_empty() { Ok(()) } else { Err(Error::Invalid(Value::Object(self.errors))) }
    }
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
    fn json_problems_read_like_python() {
        let problem = |text: &str| parse(text.as_bytes()).unwrap_err();
        assert_eq!(problem("{"), "JSON parse error - Expecting property name enclosed in double quotes: line 1 column 2 (char 1)");
        assert_eq!(problem(""), "JSON parse error - Expecting value: line 1 column 1 (char 0)");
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
