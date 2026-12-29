//! 文字處理：摘要、閱讀時間、搜尋片段。對應 documents/search.py 與 publication.py。
//! 長度都以「字」計算，不是位元組，和 Python 相同。

use std::sync::LazyLock;

use fancy_regex::Regex;
use serde_json::{Value, json};
use unicode_normalization::UnicodeNormalization;

const EXCERPT_LENGTH: usize = 120;
const MAX_TERMS: usize = 10;
const SNIPPET_WIDTH: usize = 80;
const SNIPPET_COUNT: usize = 2;

type Rules = Vec<(Regex, &'static str)>;

fn rules(list: &[(&str, &'static str)]) -> Rules {
    list.iter().map(|(pattern, with)| (Regex::new(pattern).expect("固定的規則"), *with)).collect()
}

const GALLERY: &str = r"(^|\s):::\s*gallery\b(?:[ \t]+(?:justified|grid|masonry|vertical|carousel)\b)?|(^|\s):::(?=\s|$)";

static MARKDOWN_NOISE: LazyLock<Rules> = LazyLock::new(|| {
    rules(&[
        (GALLERY, " "),
        (r"!\[[^\]]*\]\([^)]*\)", " "),
        (r"\[([^\]]*)\]\([^)]*\)", "$1"),
        (r"```[^`]*```|~~~.*?~~~", " "),
        (r"(^|\s)#{1,6}\s+", " "),
        (r"(^|\s)(?:>|[-*+]|\d+\.)\s+", " "),
        (r"\|", " "),
        (r"(^|\s):?-{3,}:?(?=\s|$)", " "),
        (r"[*`~]+", ""),
        (r"(?<!\w)_+|_+(?!\w)", ""),
        (r"<[^>]+>", " "),
    ])
});

static SNIPPET_NOISE: LazyLock<Rules> = LazyLock::new(|| {
    rules(&[
        (r"!\[([^\]]*)\]\([^)]*\)", " $1 "),
        (r"\[([^\]]*)\]\([^)]*\)", "$1"),
        (GALLERY, " "),
        (r"(^|\s)(?:```|~~~)[\w+-]*", " "),
        (r"(^|\s)#{1,6}\s+", " "),
        (r"(^|\s)(?:>|[-*+]|\d+\.)\s+(?:\[[ xX]\]\s+)?", " "),
        (r"\|", " "),
        (r"(^|\s):?-{3,}:?(?=\s|$)", " "),
        (r"[*`~]+", ""),
        (r"(?<!\w)_+|_+(?!\w)", ""),
        (r"<[^>]+>", " "),
    ])
});

fn clean(text: &str, rules: &Rules) -> String {
    let mut text = text.to_string();
    for (pattern, with) in rules {
        text = pattern.replace_all(&text, *with).into_owned();
    }
    text
}

/// Python 的空白比 Rust 多出 \x1c–\x1f。
pub fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

pub fn normalize(text: &str) -> String {
    let text: String = text.nfc().map(|c| if c == '\0' { ' ' } else { c }).collect();
    text.split(is_space).filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ")
}

pub fn terms_of(keywords: &str) -> Vec<String> {
    normalize(keywords).split(' ').filter(|term| !term.is_empty()).take(MAX_TERMS).map(str::to_string).collect()
}

/// 很多文件開頭會重複標題，畫面上已經有標題了。
fn without_title(text: String, title: &str) -> String {
    match text.strip_prefix(title) {
        Some(rest) if !title.is_empty() => rest.trim_start_matches([' ', ':', '：', '-', '—']).to_string(),
        _ => text,
    }
}

pub fn shorten(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((end, _)) => format!("{}…", text[..end].trim_end()),
        None => text.to_string(),
    }
}

pub fn summarise(sample: &str, title: &str, format: &str) -> String {
    let text = if format == "md" { normalize(&clean(sample, &MARKDOWN_NOISE)) } else { normalize(sample) };
    shorten(&without_title(text, title), EXCERPT_LENGTH)
}

/// 中日韓文字每分鐘約 400 字，其他約 1000 字，依樣本的比例估計。
pub fn reading_minutes(sample: &str, total_length: i64) -> i64 {
    if total_length == 0 {
        return 1;
    }
    let is_cjk =
        |c: &char| matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{ac00}'..='\u{d7af}');
    let share = sample.chars().filter(is_cjk).count() as f64 / sample.chars().count().max(1) as f64;
    let per_minute = 1.0 / (share / 400.0 + (1.0 - share) / 1000.0);
    ((total_length as f64 / per_minute).ceil() as i64).max(1)
}

/// 比較名稱用，不分大小寫。
pub fn fold(text: &str) -> String {
    caseless::default_case_fold_str(text)
}

/// 文件所在的集合和標籤。公開文章不使用，所以是空的。
#[derive(Clone, Copy, Default)]
pub struct Labels<'a> {
    pub collection: &'a str,
    pub tags: &'a [String],
}

/// 搜尋結果符合了哪些欄位，以及內文片段。只能傳入這位讀者看得到的文字。
pub fn match_details(terms: &[String], title: &str, labels: Labels, body: &str, format: &str) -> Value {
    let contains = |value: &str, term: &String| fold(value).contains(&fold(term));
    let mut fields = Vec::new();
    if terms.iter().any(|term| contains(title, term)) {
        fields.push("title");
    }
    if terms.iter().any(|term| contains(labels.collection, term)) {
        fields.push("collection");
    }
    if terms.iter().any(|term| labels.tags.iter().any(|tag| contains(tag, term))) {
        fields.push("tags");
    }
    let text = if format == "md" { normalize(&clean(body, &SNIPPET_NOISE)) } else { normalize(body) };
    let text = without_title(text, title);
    let folded = fold(&text);
    let present: Vec<&String> = terms.iter().filter(|term| folded.contains(&fold(term))).collect();
    let pieces = snippets(&text, &present);
    if !pieces.is_empty() {
        fields.push("body");
    }
    json!({ "fields": fields, "snippets": pieces })
}

/// 符合處前後的文字，最多兩段、每段約 80 字，被截斷的一端加上「…」。
fn snippets(text: &str, terms: &[&String]) -> Vec<String> {
    if text.is_empty() || terms.is_empty() {
        return Vec::new();
    }
    let mut terms: Vec<&str> = terms.iter().map(|term| term.as_str()).collect();
    terms.sort_by_key(|term| std::cmp::Reverse(term.chars().count()));
    let any = terms.iter().map(|term| fancy_regex::escape(term).into_owned()).collect::<Vec<_>>().join("|");
    let Ok(pattern) = Regex::new(&format!("(?i){any}")) else { return Vec::new() };

    // 找到的位置，由位元組換算成第幾個字。
    let mut found: Vec<(usize, String)> = Vec::new();
    let (mut byte, mut index) = (0, 0);
    for hit in pattern.find_iter(text).flatten() {
        index += text[byte..hit.start()].chars().count();
        byte = hit.start();
        found.push((index, fold(hit.as_str())));
    }
    // 每個詞第一次出現的地方優先，兩個離得遠的詞才會都看得到。
    let mut seen: Vec<&str> = Vec::new();
    let mut order: Vec<usize> = Vec::new();
    for (at, key) in &found {
        if !seen.contains(&key.as_str()) {
            seen.push(key);
            order.push(*at);
        }
    }
    order.extend(found.iter().map(|(at, _)| *at));

    let chars: Vec<char> = text.chars().collect();
    let mut windows: Vec<(usize, usize)> = Vec::new();
    for at in order {
        if windows.len() == SNIPPET_COUNT {
            break;
        }
        if windows.iter().any(|&(start, end)| start <= at && at < end + SNIPPET_WIDTH / 3) {
            continue;
        }
        let end = chars.len().min(at.saturating_sub(SNIPPET_WIDTH / 3) + SNIPPET_WIDTH);
        let mut start = end.saturating_sub(SNIPPET_WIDTH);
        // 不要從英文單字的中間切開。
        if start > 0
            && chars[start - 1].is_ascii_alphanumeric()
            && start < at
            && let Some(space) = chars[start..at].iter().position(|&c| c == ' ')
        {
            start += space + 1;
        }
        windows.push((start, end));
    }
    windows.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in windows {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
        .into_iter()
        .map(|(start, end)| {
            let piece: String = chars[start..end].iter().collect();
            format!("{}{}{}", if start > 0 { "…" } else { "" }, piece.trim_matches(is_space), if end < chars.len() { "…" } else { "" })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excerpt_drops_markdown_and_the_repeated_title() {
        assert_eq!(summarise("# 標題 第一段 **重點** 與 [連結](/a/) 及 snake_case", "標題", "md"), "第一段 重點 與 連結 及 snake_case");
    }

    #[test]
    fn excerpt_counts_characters_not_bytes() {
        assert_eq!(summarise(&"字".repeat(121), "", "md"), format!("{}…", "字".repeat(120)));
        assert_eq!(summarise(&"字".repeat(120), "", "md"), "字".repeat(120));
    }

    #[test]
    fn snippets_show_words_that_are_far_apart() {
        let text = format!("甲{}乙", "。".repeat(300));
        let terms = [String::from("甲"), String::from("乙")];
        let details = match_details(&terms, "", Labels::default(), &text, "text");
        assert_eq!(details["snippets"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn search_words_are_not_patterns() {
        let details = match_details(&[String::from("a.c")], "", Labels::default(), "abc a.c", "text");
        assert_eq!(details["snippets"][0], "abc a.c");
        assert_eq!(match_details(&[String::from("(")], "", Labels::default(), "abc", "text")["fields"], json!([]));
    }
}
