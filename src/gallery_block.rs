//! Markdown 裡的相簿區塊 `:::gallery 版面 … :::`。規則和前端的 gallery.ts 相同。

use std::sync::LazyLock;

use regex::Regex;

static OPEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^:::[ \t]*gallery(?:[ \t]+(\S+))?[ \t]*$").expect("固定的規則"));
static CLOSE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^:::[ \t]*$").expect("固定的規則"));
static FENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s{0,3}(`{3,}|~{3,})").expect("固定的規則"));
static PICTURE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^!\[[^\]]*\]\([^)\s]*\)$").expect("固定的規則"));

/// 縮排幾格；一個 Tab 補到 4 的倍數。
fn indent(line: &str) -> usize {
    line.chars().take_while(|c| matches!(c, ' ' | '\t')).fold(0, |width, c| if c == '\t' { width / 4 * 4 + 4 } else { width + 1 })
}

/// 最後一個相簿區塊的第一行，和結束的那一行（可以沒有）。程式碼區塊裡的不算。
fn last_block(lines: &[String]) -> Option<(usize, Option<usize>)> {
    let (mut found, mut fence, mut at) = (None, None, 0);
    while at < lines.len() {
        let line = &lines[at];
        let mark = FENCE.captures(line).and_then(|found| found[1].chars().next());
        if mark.is_some() && (fence.is_none() || fence == mark) {
            fence = if fence.is_some() { None } else { mark };
        } else if fence.is_none() && indent(line) < 4 && OPEN.is_match(line.trim()) {
            let end = (at + 1..lines.len()).find(|&later| indent(&lines[later]) < 4 && CLOSE.is_match(lines[later].trim()));
            found = Some((at, end));
            at = end.unwrap_or(lines.len());
        }
        at += 1;
    }
    found
}

fn opening(layout: &str) -> String {
    if layout.is_empty() { ":::gallery".into() } else { format!(":::gallery {layout}") }
}

fn split(text: &str) -> Vec<String> {
    text.trim_end_matches('\n').split('\n').map(str::to_string).collect()
}

/// 把圖片放進最後一個相簿區塊；沒有的話在最後面新增一個。
pub fn add_pictures(text: &str, pictures: &[String], layout: &str) -> String {
    let mut lines = if text.trim().is_empty() { Vec::new() } else { split(text) };
    let Some((start, end)) = last_block(&lines) else {
        if lines.last().is_some_and(|line| !line.trim().is_empty()) {
            lines.push(String::new());
        }
        lines.push(opening(layout));
        lines.extend_from_slice(pictures);
        lines.push(":::".into());
        return lines.join("\n") + "\n";
    };
    let at = end.unwrap_or(lines.len());
    let before = if at - 1 > start { lines[at - 1].trim() } else { "" };
    // 圖片要自己一段才會成為相簿，所以和文字之間空一行。
    let gap = !before.is_empty() && !PICTURE.is_match(before);
    lines.splice(at..at, gap.then(String::new).into_iter().chain(pictures.iter().cloned()));
    if end.is_none() {
        lines.push(":::".into());
    }
    lines.join("\n") + "\n"
}

/// 改最後一個相簿區塊的版面；沒有區塊或不用改時是 None。
pub fn relabel(text: &str, layout: &str) -> Option<String> {
    let mut lines = split(text);
    let (start, _) = last_block(&lines)?;
    if lines[start].trim() == opening(layout) {
        return None;
    }
    lines[start] = opening(layout);
    Some(lines.join("\n") + "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(text: &str) -> String {
        add_pictures(text, &["![](/a)".into()], "grid")
    }

    #[test]
    fn pictures_go_into_the_last_block() {
        assert_eq!(add(""), ":::gallery grid\n![](/a)\n:::\n");
        assert_eq!(add("# 標題\n\n"), "# 標題\n\n:::gallery grid\n![](/a)\n:::\n");
        assert_eq!(add(":::gallery\n![](/b)\n:::\n後面"), ":::gallery\n![](/b)\n![](/a)\n:::\n後面\n");
        assert_eq!(add(":::Gallery x\n文字"), ":::Gallery x\n文字\n\n![](/a)\n:::\n");
        assert_eq!(add(":::gallery\n:::"), ":::gallery\n![](/a)\n:::\n");
    }

    #[test]
    fn code_and_indented_lines_are_not_blocks() {
        assert_eq!(add("```\n:::gallery\n```"), "```\n:::gallery\n```\n\n:::gallery grid\n![](/a)\n:::\n");
        assert_eq!(add("\t:::gallery"), "\t:::gallery\n\n:::gallery grid\n![](/a)\n:::\n");
    }

    #[test]
    fn relabel_changes_only_what_differs() {
        assert_eq!(relabel("甲\n:::gallery grid\n:::", ""), Some("甲\n:::gallery\n:::\n".into()));
        assert_eq!(relabel(":::gallery grid", "grid"), None);
        assert_eq!(relabel("沒有", "grid"), None);
    }
}
