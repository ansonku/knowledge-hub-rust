//! 連結本收哪些網址，以及兩個網址是不是同一頁。對應 linkbooks/addresses.py；這裡不會連到任何網址。

use std::{net::Ipv6Addr, sync::LazyLock};

use regex::Regex;
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

use crate::{django, input, text};

const MAX_LENGTH: usize = 2000;
const BASE58: &str = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
const WRONG: &str = "這不是正確的網址。";

/// Python 的 urlsplit() 拆出來的各部分。
struct Parts<'a> {
    scheme: String,
    place: &'a str,
    host: String,
    port: Option<u16>,
    path: &'a str,
    query: &'a str,
    fragment: &'a str,
}

fn is_ip_literal(host: &str) -> bool {
    if let Some(rest) = host.strip_prefix(['v', 'V']) {
        return rest.split_once('.').is_some_and(|(version, address)| {
            !version.is_empty() && version.bytes().all(|b| b.is_ascii_hexdigit()) && !address.is_empty()
        });
    }
    let (address, zone) = host.split_once('%').map_or((host, None), |(address, zone)| (address, Some(zone)));
    address.parse::<Ipv6Addr>().is_ok() && zone.is_none_or(|zone| !zone.is_empty() && !zone.contains('%'))
}

fn split(url: &str) -> Option<Parts<'_>> {
    let is_scheme = |name: &str| {
        name.starts_with(|c: char| c.is_ascii_alphabetic()) && name.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    };
    let (scheme, rest) = match url.split_once(':') {
        Some((name, rest)) if is_scheme(name) => (name.to_lowercase(), rest),
        _ => (String::new(), url),
    };
    let (place, rest) = match rest.strip_prefix("//") {
        Some(rest) => rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len())),
        None => ("", rest),
    };
    let (rest, fragment) = rest.split_once('#').unwrap_or((rest, ""));
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    // 有些字元正規化之後會變成 / 或 @，看起來像另一個網站。
    let plain: String = place.chars().filter(|c| !"@:#?".contains(*c)).collect();
    let normal: String = plain.nfkc().collect();
    if normal != plain && normal.contains(['/', '?', '#', '@', ':']) {
        return None;
    }
    let host = place.rsplit_once('@').map_or(place, |(_, host)| host);
    if place.contains('[') != place.contains(']') {
        return None;
    }
    let (host, port) = if place.contains('[') {
        let (host, after) = host.strip_prefix('[')?.split_once(']')?;
        if !is_ip_literal(host) || !(after.is_empty() || after.starts_with(':')) {
            return None;
        }
        (host, after.strip_prefix(':').unwrap_or(""))
    } else {
        host.split_once(':').unwrap_or((host, ""))
    };
    let port = match port {
        "" => None,
        port if port.bytes().all(|b| b.is_ascii_digit()) => {
            let digits = port.trim_start_matches('0');
            Some(if digits.is_empty() { 0 } else { digits.parse().ok()? })
        }
        _ => return None,
    };
    let host = match host.split_once('%') {
        Some((name, zone)) => format!("{}%{zone}", name.to_lowercase()),
        None => host.to_lowercase(),
    };
    Some(Parts { scheme, place, host, port, path, query, fragment })
}

/// 去掉前後空白的網址，或是不能用的原因。`http://wiki/` 這種內部的單一名稱可以用。
pub fn checked(value: &str) -> Result<String, String> {
    static UNSAFE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"[\s\x00-\x1f\x7f\\<>"]"#).expect("固定的規則"));
    let url = value.trim_matches(text::is_space);
    if url.is_empty() {
        return Err("請輸入網址。".into());
    }
    if url.chars().count() > MAX_LENGTH {
        return Err(format!("網址最長 {MAX_LENGTH} 個字。"));
    }
    if UNSAFE.is_match(url) {
        return Err("網址裡不能有空白或特殊符號。".into());
    }
    let parts = split(url).ok_or(WRONG)?;
    if !matches!(parts.scheme.as_str(), "http" | "https") {
        return Err("只能使用 http 或 https 開頭的網址。".into());
    }
    if parts.host.is_empty() {
        return Err(WRONG.into());
    }
    if parts.place.contains('@') {
        return Err("網址裡不能有帳號或密碼。".into());
    }
    Ok(url.into())
}

/// 網址的網域名稱，沒有埠號。
pub fn host_of(url: &str) -> Option<String> {
    split(url).map(|parts| parts.host).filter(|host| !host.is_empty())
}

/// claude.ai 的同一份文件有兩種寫法：UUID，或同一個數字的 Base58。
fn claude_document(parts: &Parts) -> Option<Uuid> {
    if !matches!(parts.host.as_str(), "claude.ai" | "www.claude.ai") {
        return None;
    }
    let path = parts.path.strip_prefix("/code/artifact/").or_else(|| parts.path.strip_prefix("/artifact/"))?;
    let name = path.strip_suffix('/').unwrap_or(path);
    if name.is_empty() || name.contains('/') {
        return None;
    }
    if let Some(id) = input::python_id(name) {
        return Some(id);
    }
    if !(16..=22).contains(&name.chars().count()) {
        return None;
    }
    let number = name.chars().try_fold(0u128, |number, letter| number.checked_mul(58)?.checked_add(BASE58.find(letter)? as u128));
    number.map(Uuid::from_u128)
}

/// 同一頁的兩個網址會得到相同的值。只能傳入 `checked` 通過的網址。
pub fn key_of(url: &str) -> String {
    let Some(parts) = split(url) else { return String::new() };
    let plain = match claude_document(&parts) {
        Some(document) => format!("claude:{document}"),
        None => {
            let usual = if parts.scheme == "https" { 443 } else { 80 };
            let port = parts.port.filter(|port| *port != usual).map_or(String::new(), |port| format!(":{port}"));
            // 很多網站用查詢參數分辨頁面；#/ 和 #! 是網頁自己的路徑。
            let query = if parts.query.is_empty() { String::new() } else { format!("?{}", parts.query) };
            let fragment = if parts.fragment.starts_with(['/', '!']) { format!("#{}", parts.fragment) } else { String::new() };
            format!("{}{port}{}{query}{fragment}", parts.host, parts.path.trim_end_matches('/'))
        }
    };
    django::hex(&Sha256::digest(plain.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 樣本和答案由 contract-tests/addresses.py 用 Django 版產生。
    #[test]
    #[ignore = "需要 ADDRESSES 指到樣本檔"]
    fn same_as_django() {
        let samples = std::fs::read_to_string(std::env::var("ADDRESSES").unwrap()).unwrap();
        let samples: Vec<(String, String, String)> = serde_json::from_str(&samples).unwrap();
        let wrong: Vec<_> = samples
            .iter()
            .filter_map(|(url, problem, key)| {
                let mine = checked(url).map_or_else(|problem| (problem, String::new()), |url| (String::new(), key_of(&url)));
                (mine != (problem.clone(), key.clone())).then_some((url, problem, mine.0))
            })
            .collect();
        assert!(wrong.is_empty(), "{} 個中有 {} 個不同：{:#?}", samples.len(), wrong.len(), &wrong[..wrong.len().min(12)]);
    }

    #[test]
    fn one_page_has_one_key() {
        let same = |a, b| assert_eq!(key_of(a), key_of(b), "{a} {b}");
        same("https://Example.com:443/a/", "http://example.com/a#top");
        same("https://claude.ai/artifact/00000000-0000-0000-0000-000000000001", "https://www.claude.ai/code/artifact/1111111111111112/");
        assert_ne!(key_of("https://a.com/?x=1"), key_of("https://a.com/?x=2"));
        assert_ne!(key_of("https://a.com/#/x"), key_of("https://a.com/#/y"));
        assert!(checked("http://wiki/").is_ok());
        for url in
            ["", "ftp://a", "https://", "https://a:b@c/", "https://a b", "http://[1.2.3.4]/", "http://a:99999/", "javascript:alert(1)"]
        {
            assert!(checked(url).is_err(), "{url}");
        }
    }
}
