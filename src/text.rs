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

/// 內文以外符合的欄位。
fn labelled(terms: &[String], title: &str, labels: Labels) -> Vec<&'static str> {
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
    fields
}

/// 搜尋結果符合了哪些欄位，以及內文片段。只能傳入這位讀者看得到的文字。
pub fn match_details(terms: &[String], title: &str, labels: Labels, body: &str, format: &str) -> Value {
    let mut fields = labelled(terms, title, labels);
    let text = if format == "md" { normalize(&clean(body, &SNIPPET_NOISE)) } else { normalize(body) };
    let text = without_title(text, title);
    let folded = fold(&text);
    let present: Vec<&String> = terms.iter().filter(|term| folded.contains(&fold(term))).collect();
    let pieces = snippets(&text, &present, SNIPPET_COUNT);
    if !pieces.is_empty() {
        fields.push("body");
    }
    json!({ "fields": fields, "snippets": pieces })
}

/// 符合處前後的文字，最多兩段、每段約 80 字，被截斷的一端加上「…」。
fn snippets(text: &str, terms: &[&String], count: usize) -> Vec<String> {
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
        if windows.len() == count {
            break;
        }
        if windows.iter().any(|&(start, end)| start <= at && at < end + SNIPPET_WIDTH / 3) {
            continue;
        }
        windows.push(window(&chars, at));
    }
    windows.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in windows {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged.into_iter().map(|place| piece(&chars, place)).collect()
}

/// 符合處前後大約 80 字的範圍。
fn window(chars: &[char], at: usize) -> (usize, usize) {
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
    (start, end)
}

fn piece(chars: &[char], (start, end): (usize, usize)) -> String {
    let piece: String = chars[start..end].iter().collect();
    format!("{}{}{}", if start > 0 { "…" } else { "" }, piece.trim_matches(is_space), if end < chars.len() { "…" } else { "" })
}

// ---- PDF：以頁為單位 -----------------------------------------------------------------------

/// 搜尋結果「展開全部」時一次列出幾頁。
const PAGES_SHOWN: usize = 20;
/// 目錄頁：標題和頁碼之間用一排點連起來，有好幾行。
static DOT_LEADER: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"(?:\. ?){5}").expect("固定的規則"));
const CONTENTS_ENTRIES: usize = 5;

/// 一個詞在 PDF 的文字裡可能的寫法。有些規格書的底線是畫上去的線，頁面上的 REG_A_LOCK 抽出來是「REG A LOCK」。
pub fn pdf_spellings(term: &str) -> Vec<String> {
    let mut drawn = String::new();
    for c in term.chars() {
        match c {
            '_' if drawn.ends_with(' ') => {}
            '_' => drawn.push(' '),
            _ => drawn.push(c),
        }
    }
    if drawn == term || drawn.trim_matches(is_space).is_empty() { vec![term.into()] } else { vec![term.into(), drawn] }
}

fn pdf_words(terms: &[String]) -> Vec<regex::Regex> {
    let any = |term: &String| pdf_spellings(term).iter().map(|one| regex::escape(one)).collect::<Vec<_>>().join("|");
    terms.iter().filter_map(|term| regex::Regex::new(&format!("(?i){}", any(term))).ok()).collect()
}

/// 有符合的一頁。
struct Page<'a> {
    number: usize,
    text: &'a str,
    /// 有哪些詞（第幾個）。
    words: Vec<usize>,
}

/// 至少有一個詞的每一頁，照檔案的順序。
fn pages_with_any<'a>(text: &'a str, words: &[regex::Regex]) -> Vec<Page<'a>> {
    let found = |(at, text): (usize, &'a str)| {
        let words: Vec<usize> = (0..words.len()).filter(|&word| words[word].is_match(text)).collect();
        (!words.is_empty()).then_some(Page { number: at + 1, text, words })
    };
    text.split(crate::pdf::PAGE_BREAK).enumerate().filter_map(found).collect()
}

/// 每個詞都有的頁才算。整份都沒有的詞（在標題或標籤裡）不算。
fn with_all<'p, 'a>(pages: &'p [Page<'a>]) -> Vec<&'p Page<'a>> {
    let present: std::collections::BTreeSet<usize> = pages.iter().flat_map(|page| page.words.iter().copied()).collect();
    pages.iter().filter(|page| page.words.len() == present.len()).collect()
}

/// 一頁裡最多個不同的詞靠在一起的地方：（幾個詞，從第幾個字開始）。
fn closest(page: &str, words: &[regex::Regex]) -> (usize, usize) {
    let mut found: Vec<(usize, usize)> =
        words.iter().enumerate().flat_map(|(index, word)| word.find_iter(page).map(move |hit| (hit.start(), index))).collect();
    found.sort_unstable();
    // 由位元組換算成第幾個字。
    let (mut byte, mut index) = (0, 0);
    for (at, _) in &mut found {
        index += page[byte..*at].chars().count();
        byte = *at;
        *at = index;
    }
    let (mut best, mut first) = ((0, 0), 0);
    for last in 0..found.len() {
        while found[last].0 - found[first].0 > SNIPPET_WIDTH * 2 / 3 {
            first += 1;
        }
        let together = (0..words.len()).filter(|&word| found[first..=last].iter().any(|hit| hit.1 == word)).count();
        if together > best.0 {
            best = (together, found[first].0);
        }
    }
    best
}

fn piece_at(page: &str, at: usize) -> String {
    let chars: Vec<char> = page.chars().collect();
    piece(&chars, window(&chars, at))
}

/// 每個詞都有的頁，一次一部分；每頁附上詞靠得最近的那一段。
pub fn pdf_pages(text: &str, terms: &[String], page: usize) -> Value {
    let words = pdf_words(terms);
    let pages = pages_with_any(text, &words);
    let found = with_all(&pages);
    let shown = found.iter().skip((page - 1) * PAGES_SHOWN).take(PAGES_SHOWN);
    json!({
        "count": found.len(), "page": page, "page_size": PAGES_SHOWN,
        "results": shown.map(|page| json!({ "page": page.number, "snippet": piece_at(page.text, closest(page.text, &words).1) })).collect::<Vec<_>>(),
    })
}

/// PDF 的 `match_details`：另外有每個片段在第幾頁，和總共幾頁符合。
///
/// 最符合的頁在前：詞最多、靠得最近；接著是還沒出現的詞最多的頁。其他都一樣時前面的頁優先，目錄排在最後。
pub fn pdf_details(terms: &[String], title: &str, labels: Labels, body: &str) -> Value {
    let words = pdf_words(terms);
    let mut pages = pages_with_any(body, &words);
    let total = with_all(&pages).len();
    // 只有一個詞時不需要找靠得最近的地方。
    let mut ranks: Vec<(bool, usize, Option<usize>)> = pages
        .iter()
        .map(|page| {
            let (together, place) = if page.words.len() > 1 { closest(page.text, &words) } else { (1, 0) };
            let is_contents = DOT_LEADER.find_iter(page.text).count() >= CONTENTS_ENTRIES;
            (!is_contents, together, (page.words.len() > 1).then_some(place))
        })
        .collect();
    let mut missing: Vec<usize> = (0..words.len()).collect();
    let mut chosen = Vec::new();
    while chosen.len() < SNIPPET_COUNT {
        let rank = |&at: &usize| {
            let page = &pages[at];
            let news = page.words.iter().filter(|word| missing.contains(word)).count();
            (news, page.words.len(), ranks[at].0, ranks[at].1, std::cmp::Reverse(page.number))
        };
        let Some(best) = (0..pages.len()).max_by_key(rank) else { break };
        let page = pages.remove(best);
        missing.retain(|word| !page.words.contains(word));
        chosen.push((page, ranks.remove(best)));
    }
    let spellings: Vec<String> = terms.iter().flat_map(|term| pdf_spellings(term)).collect();
    let spellings: Vec<&String> = spellings.iter().collect();
    let (mut pieces, mut numbers) = (Vec::new(), Vec::new());
    for (page, (_, together, place)) in &chosen {
        let texts = match place {
            Some(place) if *together == page.words.len() || chosen.len() > 1 => vec![piece_at(page.text, *place)],
            // 只有一頁符合時，可以顯示這一頁的兩段。
            _ => snippets(page.text, &spellings, if chosen.len() == 1 { SNIPPET_COUNT } else { 1 }),
        };
        numbers.extend(texts.iter().map(|_| page.number));
        pieces.extend(texts);
    }
    let mut fields = labelled(terms, title, labels);
    if !pieces.is_empty() {
        fields.push("body");
    }
    json!({ "fields": fields, "snippets": pieces, "pages": numbers, "page_total": total })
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

    fn words(text: &str) -> Vec<String> {
        text.split(' ').map(str::to_string).collect()
    }

    #[test]
    fn pdf_results_name_their_pages() {
        let text = "Contents . . . . . . . . . . . . . . . . . . . . . . . . . . watchdog reset\u{c}watchdog\u{c}the watchdog reset\u{c}REG A LOCK";
        let details = pdf_details(&words("watchdog reset"), "", Labels::default(), text);
        assert_eq!((&details["pages"], &details["page_total"]), (&json!([3, 1]), &json!(2)));
        let drawn = pdf_details(&words("reg_a_lock"), "", Labels::default(), text);
        assert_eq!((&drawn["pages"], &drawn["snippets"]), (&json!([4]), &json!(["REG A LOCK"])));
        assert_eq!(pdf_pages(text, &words("watchdog nowhere"), 1)["count"], 3);
        assert_eq!(pdf_pages(text, &words("nowhere"), 1)["count"], 0);
    }

    #[test]
    fn underscores_may_be_drawn_lines() {
        assert_eq!(pdf_spellings("A__B_"), ["A__B_", "A B "]);
        assert_eq!(pdf_spellings("_"), ["_"]);
        assert_eq!(pdf_spellings("plain"), ["plain"]);
    }
}
