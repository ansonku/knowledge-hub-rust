//! 讀出 HTML 裡看得到的文字和樣式。逐步對應 Python 的 html.parser，兩邊的搜尋內容才會相同。

use std::{collections::HashMap, sync::LazyLock};

static ENTITIES: LazyLock<HashMap<&str, String>> = LazyLock::new(|| {
    let decode = |codes: &str| codes.split(' ').filter_map(|code| code.parse().ok().and_then(char::from_u32)).collect();
    include_str!("../assets/entities.txt")
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(name, codes)| (name, decode(codes)))
        .collect()
});

/// Python 的 html.unescape()。
pub fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let used = match rest.strip_prefix('#') {
            Some(number) => numeric(number, &mut out).map(|length| length + 1),
            None => named(rest, &mut out),
        };
        match used {
            Some(length) => rest = &rest[length..],
            None => out.push('&'),
        }
    }
    out + rest
}

fn numeric(text: &str, out: &mut String) -> Option<usize> {
    let hex = text.starts_with(['x', 'X']);
    let digits = &text[usize::from(hex)..];
    let length = digits.bytes().take_while(|b| if hex { b.is_ascii_hexdigit() } else { b.is_ascii_digit() }).count();
    if length == 0 {
        return None;
    }
    let number = u32::from_str_radix(&digits[..length], if hex { 16 } else { 10 }).unwrap_or(u32::MAX);
    const WINDOWS: [char; 32] = [
        '\u{20ac}', '\u{81}', '\u{201a}', '\u{192}', '\u{201e}', '\u{2026}', '\u{2020}', '\u{2021}', '\u{2c6}', '\u{2030}', '\u{160}',
        '\u{2039}', '\u{152}', '\u{8d}', '\u{17d}', '\u{8f}', '\u{90}', '\u{2018}', '\u{2019}', '\u{201c}', '\u{201d}', '\u{2022}',
        '\u{2013}', '\u{2014}', '\u{2dc}', '\u{2122}', '\u{161}', '\u{203a}', '\u{153}', '\u{9d}', '\u{17e}', '\u{178}',
    ];
    match number {
        0 => out.push('\u{fffd}'),
        0x80..=0x9f => out.push(WINDOWS[number as usize - 0x80]),
        1..=8 | 0xb | 0xe..=0x1f | 0x7f | 0xfdd0..=0xfdef => {}
        _ if number <= 0x10ffff && number & 0xfffe == 0xfffe => {}
        _ => out.push(char::from_u32(number).unwrap_or('\u{fffd}')),
    }
    let end = usize::from(hex) + length;
    Some(end + usize::from(text[end..].starts_with(';')))
}

fn named(text: &str, out: &mut String) -> Option<usize> {
    let mut end = text.char_indices().take(32).find(|(_, c)| "\t\n\u{c} <&#;".contains(*c)).map(|(at, _)| at);
    let most = text.char_indices().nth(32).map_or(text.len(), |(at, _)| at);
    let length = *end.get_or_insert(most);
    if length == 0 {
        return None;
    }
    let length = length + usize::from(text[length..].starts_with(';'));
    let name = &text[..length];
    if let Some(value) = ENTITIES.get(name) {
        out.push_str(value);
        return Some(length);
    }
    // 沒有完全符合時，用開頭最長的名稱。
    let mut ends: Vec<usize> = name.char_indices().map(|(at, _)| at).skip(2).collect();
    ends.reverse();
    match ends.into_iter().find_map(|at| ENTITIES.get(&name[..at]).map(|value| (at, value))) {
        Some((at, value)) => {
            out.push_str(value);
            out.push_str(&name[at..]);
        }
        None => {
            out.push('&');
            out.push_str(name);
        }
    }
    Some(length)
}

trait Reader {
    fn start(&mut self, tag: &str);
    fn end(&mut self, tag: &str);
    fn data(&mut self, text: &str);
}

fn is_space(byte: u8) -> bool {
    matches!(byte, b'\t' | b'\n' | b'\r' | 0xc | b' ')
}

fn skip(text: &[u8], mut at: usize, wanted: impl Fn(u8) -> bool) -> usize {
    while at < text.len() && wanted(text[at]) {
        at += 1;
    }
    at
}

fn tag_name(text: &[u8], at: usize) -> usize {
    skip(text, at, |b| !is_space(b) && b != b'/' && b != b'>')
}

/// 一個屬性，回傳結束的位置。
fn attribute(text: &[u8], at: usize) -> Option<usize> {
    let before = *text.get(at.checked_sub(1)?)?;
    let first = *text.get(at)?;
    if !(is_space(before) || matches!(before, b'\'' | b'"' | b'/')) || is_space(first) || matches!(first, b'/' | b'>') {
        return None;
    }
    let name = skip(text, at + 1, |b| !is_space(b) && !matches!(b, b'/' | b'=' | b'>'));
    let equals = skip(text, name, is_space);
    if text.get(equals) != Some(&b'=') {
        return Some(name);
    }
    let value = skip(text, equals + 1, is_space);
    match text.get(value) {
        Some(&quote @ (b'\'' | b'"')) => match text[value + 1..].iter().position(|&b| b == quote) {
            Some(length) => Some(value + length + 2),
            // 引號沒有結束：當成沒有值，引號屬於下一個屬性。
            None if value > equals + 1 => Some(value - 1),
            None => Some(name),
        },
        _ => Some(skip(text, value, |b| !is_space(b) && b != b'>')),
    }
}

/// 標籤結束的位置；沒有 `>` 時是 None。
fn tag_end(text: &[u8], name: usize) -> Option<usize> {
    let gap = |at| skip(text, at, |b| is_space(b) || b == b'/');
    let mut at = gap(tag_name(text, name));
    while let Some(end) = attribute(text, at) {
        at = gap(end);
    }
    if text.get(at) == Some(&b'>') {
        return Some(at + 1);
    }
    (text[at - 1] == b'>').then_some(at)
}

/// 標籤名稱或屬性後面的空白；`/>` 的斜線不算。
fn gap(text: &[u8], mut at: usize) -> usize {
    while at < text.len() && (is_space(text[at]) || (text[at] == b'/' && text.get(at + 1) != Some(&b'>'))) {
        at += 1;
    }
    at
}

fn read(source: &str, reader: &mut impl Reader) {
    let text = source.as_bytes();
    let n = text.len();
    let find = |from: usize, wanted: &str| source.get(from..).and_then(|rest| rest.find(wanted)).map(|at| at + from);
    // 目前在哪個只能用結束標籤離開的元素裡，以及裡面的 &…; 要不要轉換。
    let mut raw: Option<(String, bool)> = None;
    let mut at = 0;
    while at < n {
        let next = match &raw {
            None => find(at, "<").unwrap_or(n),
            Some((tag, _)) if tag == "plaintext" => n,
            Some((tag, _)) => {
                let mut from = at;
                loop {
                    match find(from, "</") {
                        None => break n + 1,
                        Some(found) => {
                            let end = found + 2 + tag.len();
                            let same = text.get(found + 2..end).is_some_and(|name| name.eq_ignore_ascii_case(tag.as_bytes()));
                            if same && text.get(end).is_some_and(|&b| is_space(b) || b == b'/' || b == b'>') {
                                break found;
                            }
                            from = found + 2;
                        }
                    }
                }
            }
        };
        let escapable = raw.as_ref().is_none_or(|(_, escapable)| *escapable);
        let mut data = |from: usize, to: usize| {
            if from < to {
                let piece = &source[from..to];
                if escapable { reader.data(&unescape(piece)) } else { reader.data(piece) }
            }
        };
        if next > n {
            data(at, n);
            return;
        }
        data(at, next);
        at = next;
        if at == n {
            break;
        }
        let letter = |at: usize| text.get(at).is_some_and(u8::is_ascii_alphabetic);
        let rest = &source[at..];
        if letter(at + 1) {
            let Some(end) = tag_end(text, at + 1) else { return };
            let name_end = tag_name(text, at + 1);
            let tag = source[at + 1..name_end].to_lowercase();
            let mut k = gap(text, name_end);
            while k < end
                && let Some(after) = attribute(text, k)
            {
                k = gap(text, after);
            }
            match source.get(k..end).unwrap_or("").trim() {
                ">" => {
                    reader.start(&tag);
                    match tag.as_str() {
                        "script" | "style" | "xmp" | "iframe" | "noembed" | "noframes" | "plaintext" => raw = Some((tag, false)),
                        "textarea" | "title" => raw = Some((tag, true)),
                        _ => {}
                    }
                }
                "/>" => {
                    reader.start(&tag);
                    reader.end(&tag);
                }
                _ => reader.data(&source[at..end]),
            }
            at = end;
        } else if rest.starts_with("</") {
            if at + 2 == n {
                reader.data("</");
                return;
            }
            let Some(close) = find(at + 2, ">") else { return };
            if letter(at + 2) {
                let Some(end) = tag_end(text, at + 2) else { return };
                reader.end(&source[at + 2..tag_name(text, at + 2)].to_lowercase());
                raw = None;
                at = end;
            } else {
                at = close + 1;
            }
        } else if rest.starts_with("<!--") {
            let start = at + 4;
            let abrupt = if source[start..].starts_with('>') { 1 } else { 2 * usize::from(source[start..].starts_with("->")) };
            let closed = [find(start, "-->").map(|at| at + 3), find(start, "--!>").map(|at| at + 4)];
            match (abrupt, closed.into_iter().flatten().min()) {
                (0, None) => return,
                (0, Some(end)) => at = end,
                (length, _) => at = start + length,
            }
        } else if rest.starts_with("<![CDATA[") {
            let Some(end) = find(at + 9, "]]>") else { return };
            at = end + 3;
        } else if rest.starts_with("<?") || rest.starts_with("<!") {
            let from = if text[at..].get(..9).is_some_and(|start| start.eq_ignore_ascii_case(b"<!doctype")) { at + 9 } else { at + 2 };
            let Some(end) = find(from, ">") else { return };
            at = end + 1;
        } else {
            reader.data("<");
            at += 1;
        }
    }
}

const SKIPPED: [&str; 4] = ["script", "style", "template", "head"];
const BLOCKS: [&str; 17] =
    ["p", "div", "article", "section", "li", "br", "td", "th", "tr", "h1", "h2", "h3", "h4", "h5", "h6", "pre", "hr"];

#[derive(Default)]
struct VisibleText {
    hidden: Vec<String>,
    text: String,
}

impl Reader for VisibleText {
    fn start(&mut self, tag: &str) {
        if SKIPPED.contains(&tag) || (tag == "title" && self.hidden == ["head"]) {
            self.hidden.push(tag.into());
        } else if self.hidden.is_empty() && BLOCKS.contains(&tag) {
            self.text.push(' ');
        }
    }
    fn end(&mut self, tag: &str) {
        if self.hidden.last().is_some_and(|last| last == tag) {
            self.hidden.pop();
        } else if self.hidden.is_empty() && BLOCKS.contains(&tag) {
            self.text.push(' ');
        }
    }
    fn data(&mut self, text: &str) {
        if self.hidden.is_empty() || self.hidden == ["head", "title"] {
            self.text.push_str(text);
        }
    }
}

/// 看得到的文字，加上網頁標題。
pub fn visible_text(source: &str) -> String {
    let mut reader = VisibleText::default();
    read(source, &mut reader);
    reader.text
}

#[derive(Default)]
struct Styles {
    inside: bool,
    blocks: Vec<String>,
}

impl Reader for Styles {
    fn start(&mut self, tag: &str) {
        self.inside |= tag == "style";
    }
    fn end(&mut self, tag: &str) {
        self.inside &= tag != "style";
    }
    fn data(&mut self, text: &str) {
        if self.inside {
            self.blocks.push(text.into());
        }
    }
}

/// 每個 `<style>` 的內容。
pub fn style_blocks(source: &str) -> Vec<String> {
    let mut reader = Styles::default();
    read(source, &mut reader);
    reader.blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn character_references_follow_python() {
        for (text, expected) in [
            ("&amp;&lt&notit;&notin;", "&<¬it;∉"),
            ("&#65;&#x42&#0;&#128;&#1;&#xD800;&#99999999999;", "AB\u{fffd}€\u{fffd}\u{fffd}"),
            ("& &x; &# &#x; a&b", "& &x; &# &#x; a&b"),
            ("&中文;", "&中文;"),
        ] {
            assert_eq!(unescape(text), expected, "{text}");
        }
    }

    #[test]
    fn only_visible_text_is_searchable() {
        let page = "<!doctype html><head><title>標&amp;題</title><style>x</style></head><p>一<b>二</b></p><script>'<p>'</script>三<br/>四<!-- x --> 5 < 6";
        assert_eq!(visible_text(page), "標&題 一二 三  四 5 < 6");
        assert_eq!(style_blocks("<style>a{}</style><STYLE type='x>'>b</style ><style/>c"), ["a{}", "b"]);
    }

    #[test]
    fn broken_tags_do_not_loop_or_panic() {
        for text in [
            "<",
            "</",
            "</>",
            "<a",
            "<a href='",
            "<a href= 'x>y",
            "<a b='c'd>",
            "<a/ >",
            "<!",
            "<!-",
            "<!-->",
            "<!--->",
            "<![CDATA[x",
            "<?x",
            "<script>x",
            "中<文>",
            "<a\u{3000}中='文'>",
        ] {
            visible_text(text);
        }
    }
}
