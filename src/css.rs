//! 只保留安全的 CSS。對應 Python 的 tinycss2：同樣的切割方式、同樣的輸出。

/// 比這個更深的巢狀內容一定會被丟掉，所以不必記住內容。
const DEEPEST: usize = 40;

#[derive(Debug)]
pub enum Token {
    Space(String),
    Comment,
    Ident(String),
    At,
    Hash {
        value: String,
        is_id: bool,
    },
    Text(String),
    Url(String),
    Range(u32, u32),
    Number(String),
    Percent(String),
    Length {
        number: String,
        unit: String,
    },
    /// `(`、`[` 或 `{` 開頭的一塊。
    Block(char, Vec<Token>),
    Function(String, Vec<Token>),
    Sign(String),
    /// 寫錯的地方，輸出時的文字。
    Wrong(&'static str),
}

use Token::*;

impl Token {
    fn is(&self, sign: &str) -> bool {
        matches!(self, Sign(value) if value == sign)
    }
    fn is_gap(&self) -> bool {
        matches!(self, Space(_) | Comment)
    }
}

fn is_name(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii()
}

fn is_name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || !c.is_ascii()
}

struct Source {
    text: Vec<char>,
    at: usize,
}

impl Source {
    fn get(&self, ahead: usize) -> Option<char> {
        self.text.get(self.at + ahead).copied()
    }
    fn starts(&self, wanted: &str) -> bool {
        wanted.chars().enumerate().all(|(ahead, c)| self.get(ahead) == Some(c))
    }
    fn take_while(&mut self, most: usize, wanted: impl Fn(char) -> bool) -> String {
        let start = self.at;
        while self.at - start < most && self.get(0).is_some_and(&wanted) {
            self.at += 1;
        }
        self.text[start..self.at].iter().collect()
    }
    fn spaces(&mut self) -> String {
        self.take_while(usize::MAX, |c| matches!(c, ' ' | '\n' | '\t'))
    }
    fn is_escape(&self, ahead: usize) -> bool {
        self.get(ahead) == Some('\\') && self.get(ahead + 1) != Some('\n')
    }
    fn is_ident(&self) -> bool {
        match self.get(0) {
            Some('-') => self.get(1).is_some_and(|c| is_name_start(c) || c == '-') || self.is_escape(1),
            Some('\\') => self.is_escape(0),
            Some(c) => is_name_start(c),
            None => false,
        }
    }
    /// 反斜線之後的部分。
    fn escape(&mut self) -> char {
        let digits = self.take_while(6, |c| c.is_ascii_hexdigit());
        if !digits.is_empty() {
            if matches!(self.get(0), Some(' ' | '\n' | '\t')) {
                self.at += 1;
            }
            let code = u32::from_str_radix(&digits, 16).unwrap_or(0);
            return char::from_u32(code).filter(|&c| c != '\0').unwrap_or('\u{fffd}');
        }
        match self.get(0) {
            Some(c) => {
                self.at += 1;
                c
            }
            None => '\u{fffd}',
        }
    }
    fn ident(&mut self) -> String {
        let mut out = String::new();
        loop {
            out += &self.take_while(usize::MAX, is_name);
            if !self.is_escape(0) {
                return out;
            }
            self.at += 1;
            out.push(self.escape());
        }
    }
    /// 引號裡的文字，和是否在檔案結尾都沒有結束。中間換行時是 None。
    fn quoted(&mut self) -> Option<(String, bool)> {
        let quote = self.text[self.at];
        self.at += 1;
        let mut out = String::new();
        loop {
            match self.get(0) {
                None => return Some((out, true)),
                Some(c) if c == quote => {
                    self.at += 1;
                    return Some((out, false));
                }
                Some('\\') => {
                    self.at += 1;
                    match self.get(0) {
                        None => {}
                        Some('\n') => self.at += 1,
                        Some(_) => out.push(self.escape()),
                    }
                }
                Some('\n') => return None,
                Some(c) => {
                    out.push(c);
                    self.at += 1;
                }
            }
        }
    }
    /// `url(` 之後沒有引號的網址。
    fn url(&mut self) -> Option<(String, bool)> {
        self.spaces();
        let mut out = String::new();
        loop {
            match self.get(0) {
                None => return Some((out, true)),
                Some(')') => {
                    self.at += 1;
                    return Some((out, false));
                }
                Some(' ' | '\n' | '\t') => {
                    self.spaces();
                    match self.get(0) {
                        None => return Some((out, true)),
                        Some(')') => {
                            self.at += 1;
                            return Some((out, false));
                        }
                        Some(_) => break,
                    }
                }
                Some('\\') if self.is_escape(0) => {
                    self.at += 1;
                    out.push(self.escape());
                }
                Some(c) if "\"'(".contains(c) || matches!(c, '\0'..='\x08' | '\x0b' | '\x0e'..='\x1f' | '\x7f') => {
                    self.at += 1;
                    break;
                }
                Some(c) => {
                    out.push(c);
                    self.at += 1;
                }
            }
        }
        // 不正確的網址，跳到右括號。
        while let Some(c) = self.get(0) {
            if self.starts("\\)") {
                self.at += 1;
            }
            self.at += 1;
            if c == ')' {
                break;
            }
        }
        None
    }
    fn number(&mut self) -> Option<String> {
        let digits = |at: usize| self.text[at.min(self.text.len())..].iter().take_while(|c| c.is_ascii_digit()).count();
        let mut end = self.at + usize::from(matches!(self.get(0), Some('+' | '-')));
        let whole = digits(end);
        let fraction = if self.text.get(end + whole) == Some(&'.') { digits(end + whole + 1) } else { 0 };
        end += if fraction > 0 { whole + 1 + fraction } else { whole };
        if whole + fraction == 0 {
            return None;
        }
        if matches!(self.text.get(end), Some('e' | 'E')) {
            let sign = usize::from(matches!(self.text.get(end + 1), Some('+' | '-')));
            let power = digits(end + 1 + sign);
            if power > 0 {
                end += 1 + sign + power;
            }
        }
        let text = self.text[self.at..end].iter().collect();
        self.at = end;
        Some(text)
    }
    fn range(&mut self) -> Token {
        let hex = |c: char| c.is_ascii_hexdigit();
        let value = |text: &str| u32::from_str_radix(text, 16).unwrap_or(0);
        let start = self.take_while(6, hex);
        let marks = self.take_while(6 - start.len(), |c| c == '?').len();
        if marks > 0 {
            return Range(value(&(start.clone() + &"0".repeat(marks))), value(&(start + &"F".repeat(marks))));
        }
        if self.get(0) == Some('-') && self.get(1).is_some_and(hex) {
            self.at += 1;
            let end = self.take_while(6, hex);
            return Range(value(&start), value(&end));
        }
        Range(value(&start), value(&start))
    }
}

pub fn tokens(css: &str, skip_comments: bool) -> Vec<Token> {
    let css = css.replace('\0', "\u{fffd}").replace("\r\n", "\n").replace(['\r', '\x0c'], "\n");
    let mut source = Source { text: css.chars().collect(), at: 0 };
    let mut stack: Vec<(Vec<Token>, Option<String>, char)> = Vec::new();
    let mut current: Vec<Token> = Vec::new();
    let close = |stack: &mut Vec<(Vec<Token>, Option<String>, char)>, current: &mut Vec<Token>| {
        let Some((outer, name, end)) = stack.pop() else { return };
        let mut inner = std::mem::replace(current, outer);
        if stack.len() > DEEPEST {
            inner.clear();
        }
        current.push(match name {
            Some(name) => Function(name, inner),
            None => Block(
                if end == '}' {
                    '{'
                } else if end == ']' {
                    '['
                } else {
                    '('
                },
                inner,
            ),
        });
    };
    while let Some(c) = source.get(0) {
        let next = source.get(1);
        if matches!(c, ' ' | '\n' | '\t') {
            current.push(Space(source.spaces()));
        } else if matches!(c, 'u' | 'U') && next == Some('+') && source.get(2).is_some_and(|c| c.is_ascii_hexdigit() || c == '?') {
            source.at += 2;
            let range = source.range();
            current.push(range);
        } else if source.starts("-->") {
            source.at += 3;
            current.push(Sign("-->".into()));
        } else if source.is_ident() {
            let name = source.ident();
            if source.get(0) != Some('(') {
                current.push(Ident(name));
                continue;
            }
            source.at += 1;
            if name.eq_ignore_ascii_case("url") {
                let start = source.at;
                source.spaces();
                let is_quoted = matches!(source.get(0), Some('"' | '\''));
                source.at = start;
                if !is_quoted {
                    match source.url() {
                        Some((value, unfinished)) => {
                            current.push(Url(value));
                            if unfinished {
                                current.push(Wrong(""));
                            }
                        }
                        None => current.push(Wrong("url([bad url])")),
                    }
                    continue;
                }
            }
            stack.push((std::mem::take(&mut current), Some(name), ')'));
        } else if let Some(number) = source.number() {
            if source.is_ident() {
                let unit = source.ident();
                current.push(Length { number, unit });
            } else if source.get(0) == Some('%') {
                source.at += 1;
                current.push(Percent(number));
            } else {
                current.push(Number(number));
            }
        } else if c == '@' {
            source.at += 1;
            if source.is_ident() {
                source.ident();
                current.push(At);
            } else {
                current.push(Sign("@".into()));
            }
        } else if c == '#' {
            source.at += 1;
            if source.get(0).is_some_and(is_name) || source.is_escape(0) && source.get(0).is_some() {
                let is_id = source.is_ident();
                let value = source.ident();
                current.push(Hash { value, is_id });
            } else {
                current.push(Sign("#".into()));
            }
        } else if matches!(c, '{' | '[' | '(') {
            source.at += 1;
            let end = match c {
                '{' => '}',
                '[' => ']',
                _ => ')',
            };
            stack.push((std::mem::take(&mut current), None, end));
        } else if stack.last().is_some_and(|(_, _, end)| *end == c) {
            source.at += 1;
            close(&mut stack, &mut current);
        } else if matches!(c, '}' | ']' | ')') {
            source.at += 1;
            current.push(Wrong(match c {
                '}' => "}",
                ']' => "]",
                _ => ")",
            }));
        } else if matches!(c, '"' | '\'') {
            match source.quoted() {
                Some((value, unfinished)) => {
                    current.push(Text(value));
                    if unfinished {
                        current.push(Wrong(""));
                    }
                }
                None => current.push(Wrong("\"[bad string]\n")),
            }
        } else if source.starts("/*") {
            source.at += 2;
            while source.at < source.text.len() && !source.starts("*/") {
                source.at += 1;
            }
            source.at += 2;
            if !skip_comments {
                current.push(Comment);
            }
        } else {
            let sign = ["<!--", "||"].into_iter().find(|sign| source.starts(sign)).map(str::to_string);
            let sign = sign.unwrap_or_else(|| if "~|^$*".contains(c) && next == Some('=') { format!("{c}=") } else { c.to_string() });
            source.at += sign.chars().count();
            current.push(Sign(sign));
        }
    }
    while !stack.is_empty() {
        close(&mut stack, &mut current);
    }
    current
}

// ---- 輸出 ----------------------------------------------------------------------------------

fn name_text(value: &str) -> String {
    let mut out = String::new();
    for c in value.chars() {
        match c {
            c if is_name(c) => out.push(c),
            '\n' => out += "\\A ",
            '\r' => out += "\\D ",
            '\x0c' => out += "\\C ",
            c => out.extend(['\\', c]),
        }
    }
    out
}

fn ident_text(value: &str) -> String {
    if value == "-" {
        return "\\-".into();
    }
    if let Some(rest) = value.strip_prefix("--") {
        return format!("--{}", name_text(rest));
    }
    let (dash, rest) = value.strip_prefix('-').map_or(("", value), |rest| ("-", rest));
    let Some(first) = rest.chars().next() else { return dash.into() };
    let start = match first {
        c if is_name_start(c) => c.to_string(),
        c if c.is_ascii_digit() => format!("\\{:X} ", c as u32),
        '-' => "\\-".into(),
        c => name_text(&c.to_string()),
    };
    format!("{dash}{start}{}", name_text(&rest[first.len_utf8()..]))
}

fn quoted_text(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\A ").replace('\r', "\\D ").replace('\x0c', "\\C ")
}

fn url_text(value: &str) -> String {
    let mut out = String::new();
    for c in value.chars() {
        match c {
            '\'' | '"' | '\\' | ' ' | '(' | ')' => out.extend(['\\', c]),
            '\t' => out += "\\9 ",
            '\n' => out += "\\A ",
            '\r' => out += "\\D ",
            '\x0c' => out += "\\C ",
            c => out.push(c),
        }
    }
    out
}

fn kind(token: &Token) -> &str {
    match token {
        Space(_) => "whitespace",
        Comment => "comment",
        Ident(_) => "ident",
        At => "at-keyword",
        Hash { .. } => "hash",
        Text(_) => "string",
        Url(_) => "url",
        Range(..) => "unicode-range",
        Number(_) => "number",
        Percent(_) => "percentage",
        Length { .. } => "dimension",
        Block('(', _) => "() block",
        Block('[', _) => "[] block",
        Block(..) => "{} block",
        Function(..) => "function",
        Sign(sign) => sign,
        Wrong(_) => "error",
    }
}

/// 這兩個接在一起會被讀成別的意思，中間要隔開。
fn runs_together(a: &str, b: &str) -> bool {
    let word = matches!(b, "ident" | "function" | "url");
    let number = matches!(b, "number" | "percentage" | "dimension");
    match a {
        "ident" if b == "() block" => true,
        "ident" | "at-keyword" | "hash" | "dimension" => word || number || matches!(b, "unicode-range" | "-" | "-->"),
        "#" | "-" | "number" => word || number || b == "unicode-range",
        "@" => word || matches!(b, "unicode-range" | "-"),
        "unicode-range" => number || matches!(b, "ident" | "function" | "?"),
        "." | "+" => number,
        "$" | "*" | "^" | "~" => b == "=",
        "|" => matches!(b, "=" | "|"),
        "/" => b == "*",
        _ => false,
    }
}

pub fn write<'a>(list: impl IntoIterator<Item = &'a Token>, out: &mut String) {
    let mut before = "";
    for token in list {
        let now = kind(token);
        if runs_together(before, now) {
            out.push_str("/**/");
        } else if before == "\\" && !matches!(token, Space(value) if value.starts_with('\n')) {
            out.push('\n');
        }
        match token {
            Space(text) | Number(text) | Sign(text) => out.push_str(text),
            Comment => out.push_str("/**/"),
            Ident(value) => out.push_str(&ident_text(value)),
            At => out.push('@'),
            Hash { value, is_id } => *out += &format!("#{}", if *is_id { ident_text(value) } else { name_text(value) }),
            Text(value) => *out += &format!("\"{}\"", quoted_text(value)),
            Url(value) => *out += &format!("url({})", url_text(value)),
            Range(start, end) if start == end => *out += &format!("U+{start:X}"),
            Range(start, end) => *out += &format!("U+{start:X}-{end:X}"),
            Percent(number) => *out += &format!("{number}%"),
            Length { number, unit } => {
                // 不要變成科學記號。
                let is_power = matches!(unit.as_str(), "e" | "E") || unit.starts_with("e-") || unit.starts_with("E-");
                *out += &format!("{number}{}", if is_power { format!("\\65 {}", name_text(&unit[1..])) } else { ident_text(unit) });
            }
            Block(open, inner) => {
                out.push(*open);
                write(inner, out);
                out.push(match open {
                    '(' => ')',
                    '[' => ']',
                    _ => '}',
                });
            }
            Function(name, inner) => {
                *out += &format!("{}(", ident_text(name));
                write(inner, out);
                out.push(')');
            }
            Wrong(text) => out.push_str(text),
        }
        before = now;
    }
}

// ---- 規則 ----------------------------------------------------------------------------------

pub struct Declaration {
    pub name: String,
    pub value: Vec<Token>,
    pub important: bool,
}

impl Declaration {
    pub fn write(&self, out: &mut String) {
        *out += &format!("{}:", ident_text(&self.name));
        write(&self.value, out);
        out.push_str(if self.important { "!important;" } else { ";" });
    }
}

/// `{ }` 或 style="" 裡的每一項；寫錯的和 @ 規則都不要。
pub fn declarations(list: Vec<Token>) -> Vec<Declaration> {
    let mut found = Vec::new();
    let mut list = list.into_iter();
    while let Some(first) = list.next() {
        if first.is_gap() || first.is(";") {
            continue;
        }
        if matches!(first, At) {
            for token in list.by_ref() {
                if matches!(token, Block('{', _)) || token.is(";") {
                    break;
                }
            }
            continue;
        }
        let rest: Vec<Token> = list.by_ref().take_while(|token| !token.is(";")).collect();
        found.extend(declaration(first, rest));
    }
    found
}

fn declaration(first: Token, rest: Vec<Token>) -> Option<Declaration> {
    let Ident(name) = first else { return None };
    let mut rest = rest.into_iter().skip_while(Token::is_gap);
    if !rest.next()?.is(":") {
        return None;
    }
    let mut value: Vec<Token> = rest.collect();
    // 結尾的 !important，中間可以有空白。
    let (mut state, mut bang, mut any, mut mixed) = (0, 0, false, false);
    for (at, token) in value.iter().enumerate() {
        if state == 0 && token.is("!") {
            (state, bang) = (1, at);
        } else if state == 1 && matches!(token, Ident(word) if word.eq_ignore_ascii_case("important")) {
            state = 2;
        } else if !token.is_gap() {
            state = 0;
            mixed |= any && matches!(token, Block('{', _));
            any = true;
        }
    }
    if mixed {
        return None;
    }
    if state == 2 {
        value.truncate(bang);
    }
    Some(Declaration { name, value, important: state == 2 })
}

/// 樣式表裡每條規則的選擇器和內容；@ 規則都不要。
pub fn rules(css: &str) -> Vec<(Vec<Token>, Vec<Token>)> {
    let mut found = Vec::new();
    let mut list = tokens(css, true).into_iter();
    while let Some(first) = list.next() {
        if first.is_gap() || first.is("<!--") || first.is("-->") {
            continue;
        }
        let is_at = matches!(first, At);
        let mut before = Vec::new();
        let mut next = Some(first);
        while let Some(token) = next {
            match token {
                Block('{', inner) => {
                    if !is_at {
                        found.push((before, inner));
                    }
                    break;
                }
                token if is_at && token.is(";") => break,
                token => before.push(token),
            }
            next = list.next();
        }
    }
    found
}
