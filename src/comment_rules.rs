//! 留言和暱稱可以是什麼內容。對應 comments/rules.py。
//! 比較時一律先轉成同一種寫法，換成全形、大寫或夾帶看不見的字都一樣會被認出來。

use std::sync::LazyLock;

use fancy_regex::Regex;
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use unicode_normalization::UnicodeNormalization;

use crate::{django, text::is_space, web::Error};

const MAX_TEXT: usize = 500;
const MAX_NAME: usize = 20;
pub const MAX_LINKS: usize = 2;
const RESERVED_NAMES: [&str; 5] = ["管理員", "成員", "站長", "admin", "administrator"];
pub const NAME_REFUSED: &str = "這個暱稱不能使用，請換一個。";
pub const WORD_REFUSED: &str = "留言含有不能使用的文字。";

fn rule(pattern: &str) -> Regex {
    Regex::new(pattern).expect("固定的規則")
}

/// 改變文字方向的符號，以及看不見或顯示成空白的字。
fn is_removed(c: char) -> bool {
    matches!(c, '\u{61c}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}' | '\u{2066}'..='\u{2069}'
        | '\u{feff}' | '\u{115f}' | '\u{1160}' | '\u{2800}' | '\u{3164}' | '\u{ffa0}')
}

/// 只用來比較：全形變半形、不分大小寫、沒有看不見的字。
pub fn fold(text: &str) -> String {
    static HIDDEN: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"\p{Cf}").expect("固定的規則"));
    let text: String = text.nfkc().filter(|&c| !is_removed(c)).collect();
    HIDDEN.replace_all(&caseless::default_case_fold_str(&text), "").into_owned()
}

pub fn squeeze(text: &str) -> String {
    fold(text).chars().filter(|&c| !is_space(c)).collect()
}

fn strip_controls(text: &str, keep: &str) -> String {
    text.chars().filter(|&c| !is_removed(c) && (keep.contains(c) || !c.is_control())).collect()
}

pub fn clean_text(value: &str) -> Result<String, Error> {
    static TRAILING: LazyLock<Regex> = LazyLock::new(|| rule(r"[^\S\n]+\n"));
    static EMPTY_LINES: LazyLock<Regex> = LazyLock::new(|| rule(r"\n{3,}"));
    let text = value.replace("\r\n", "\n").replace('\r', "\n").replace('\t', " ");
    let text = strip_controls(&text, "\n");
    let text = TRAILING.replace_all(&text, "\n");
    let text = EMPTY_LINES.replace_all(&text, "\n\n").trim().to_string();
    if squeeze(&text).is_empty() {
        return Err(Error::Invalid(json!({ "text": "請先寫留言內容。" })));
    }
    if text.chars().count() > MAX_TEXT {
        return Err(Error::Invalid(json!({ "text": format!("留言最多 {MAX_TEXT} 字。") })));
    }
    Ok(text)
}

pub fn clean_name(value: &str) -> Result<String, Error> {
    let spaced: String = value.chars().map(|c| if is_space(c) { ' ' } else { c }).collect();
    let name = strip_controls(&spaced, "").split(' ').filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ");
    if squeeze(&name).is_empty() {
        return Err(Error::Invalid(json!({ "name": "請先填暱稱。" })));
    }
    if name.chars().count() > MAX_NAME {
        return Err(Error::Invalid(json!({ "name": format!("暱稱最多 {MAX_NAME} 個字。") })));
    }
    Ok(name)
}

/// 訪客不能用成員或網站的名字。回答不說原因，否則可以用來試出誰是成員。
pub async fn check_visitor_name(db: &mut PgConnection, site_name: &str, name: &str) -> Result<(), Error> {
    let wanted = squeeze(name);
    let members: Vec<(String, String)> =
        sqlx::query_as("SELECT display_name, username FROM users_user WHERE is_active").fetch_all(db).await?;
    let is_member = members.iter().any(|(shown, username)| squeeze(shown) == wanted || squeeze(username) == wanted);
    if is_member || squeeze(site_name) == wanted || RESERVED_NAMES.iter().any(|taken| squeeze(taken) == wanted) {
        return Err(Error::Invalid(json!({ "name": NAME_REFUSED })));
    }
    Ok(())
}

/// Python 的 splitlines()。
pub fn lines(text: &str) -> Vec<&str> {
    let mut found: Vec<&str> = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let is_end = |c: char| matches!(c, '\n' | '\r' | '\x0b' | '\x0c' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}');
        let Some((at, end)) = rest.char_indices().find(|&(_, c)| is_end(c)) else {
            found.push(rest);
            break;
        };
        found.push(&rest[..at]);
        let after = &rest[at..];
        rest = after.strip_prefix("\r\n").unwrap_or(&after[end.len_utf8()..]);
    }
    found
}

/// 封鎖詞，每行一個。
pub struct Blocked(Vec<String>);

impl Blocked {
    pub fn of(words: &str) -> Self {
        Blocked(
            lines(words).into_iter().map(|line| fold(line).trim_matches(is_space).to_string()).filter(|word| !word.is_empty()).collect(),
        )
    }

    pub fn is_in(&self, text: &str) -> bool {
        let text = fold(text);
        self.0.iter().any(|word| text.contains(word.as_str()))
    }
}

const TOP_LEVEL: &str = "com|net|org|info|biz|xyz|top|site|online|shop|store|club|vip|app|dev|io|co|me|cc|tv|link|live|tw|cn|hk|jp|ru";
/// 網址其餘的部分：看得見的 ASCII 但不含逗號，逗號或中文標點後面的下一個網址才會另外算。
const TAIL: &str = r"[!-+\--~]";

pub fn count_links(text: &str) -> usize {
    static DOT: LazyLock<Regex> = LazyLock::new(|| rule(r"(?<=[a-z0-9])[。｡](?=[a-z0-9])"));
    static LINK: LazyLock<Regex> = LazyLock::new(|| {
        rule(&format!(
            r"https?://(?:(?!https?://){TAIL})*|(?<![a-z0-9@.-])www\.[a-z0-9-]+{TAIL}*|(?<![a-z0-9@._-])(?:[a-z0-9-]+\.)+(?:{TOP_LEVEL})(?![a-z0-9-])(?:[/?#:]{TAIL}*)?"
        ))
    });
    // 瀏覽器把中文句號也當成點。
    let text = DOT.replace_all(&fold(text), ".").into_owned();
    LINK.find_iter(&text).flatten().count()
}

pub fn text_hash(text: &str) -> String {
    django::hex(&Sha256::digest(squeeze(text)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn different_spellings_compare_equal() {
        assert_eq!(squeeze("Ａｄ\u{200b}ＭＩＮ "), "admin");
        assert_eq!(text_hash("好 漂亮"), text_hash("好漂亮\n"));
        assert!(Blocked::of("\n 賭 場\r\nＣasino").is_in("online CASINO") && !Blocked::of("\n\n").is_in("x"));
    }

    #[test]
    fn texts_and_names_are_tidied() {
        assert_eq!(clean_text(" a\t \r\n\r\n\r\n\r\nb\u{7}\u{202e} ").ok().as_deref(), Some("a\n\nb"));
        assert_eq!(clean_name("  小\n 明\u{1c} ").ok().as_deref(), Some("小 明"));
        assert!(clean_text("\u{3164}\u{200b}").is_err() && clean_text(&"字".repeat(501)).is_err() && clean_name(&"字".repeat(21)).is_err());
    }

    #[test]
    fn links_are_counted() {
        for (text, count) in [
            ("看 example.com，和 www.a.b/c", 2),
            ("https://a.tw/x,https://b.tw/y", 2),
            ("https://a.b/https://c.d", 2),
            ("ｅｘａｍｐｌｅ。com", 1),
            ("me@example.com 3.14 file.txt", 0),
        ] {
            assert_eq!(count_links(text), count, "{text}");
        }
    }

    #[test]
    fn lines_split_like_python() {
        assert_eq!(lines("a\r\nb\u{2028}\nc\n"), ["a", "b", "", "c"]);
        assert!(lines("").is_empty());
    }
}
