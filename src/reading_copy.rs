//! HTML 文件的靜態閱讀版：沒有程式碼、只保留安全的標籤和樣式。對應 documents/public_html.py。

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

use regex::Regex;

use crate::{
    css::{self, Token},
    markup,
};

const HTML_TAGS: &str = "a abbr article b blockquote br caption code dd del div dl dt em figcaption figure h1 h2 h3 h4 h5 h6 hr i kbd li main mark ol \
    p pre s samp section small span strong sub sup table tbody td th thead tfoot tr u ul";
const SVG_TAGS: &str = "svg g defs desc path rect circle ellipse line polyline polygon text tspan marker linearGradient radialGradient stop \
    clipPath mask use";
const SVG_ATTRIBUTES: &str = "id class role aria-label aria-labelledby aria-describedby viewBox preserveAspectRatio x y x1 y1 x2 y2 dx dy cx cy fx fy \
    r rx ry width height d points transform textLength lengthAdjust text-anchor dominant-baseline alignment-baseline refX refY markerWidth \
    markerHeight markerUnits orient gradientUnits gradientTransform offset clipPathUnits maskUnits maskContentUnits";
const PAINT: &str = "fill fill-opacity fill-rule stroke stroke-width stroke-opacity stroke-linecap stroke-linejoin stroke-dasharray stroke-dashoffset \
    stroke-miterlimit opacity stop-color stop-opacity clip-path clip-rule mask marker-start marker-mid marker-end";
const CSS_ONLY: &str = "font font-family font-size font-weight font-style text-anchor dominant-baseline alignment-baseline letter-spacing min-width \
    max-width width min-height max-height height display color background background-color border border-top border-right border-bottom border-left \
    border-color border-width border-style border-radius border-collapse box-sizing padding padding-block padding-inline padding-top padding-right \
    padding-bottom padding-left margin margin-block margin-inline margin-top margin-right margin-bottom margin-left grid-template-columns \
    grid-template-rows grid-column grid-row grid-auto-flow gap column-gap row-gap flex flex-direction flex-wrap align-items justify-content text-align \
    white-space line-height overflow overflow-x overflow-y";
const FUNCTIONS: [&str; 11] = ["var", "repeat", "minmax", "calc", "min", "max", "clamp", "rgb", "rgba", "hsl", "hsla"];

type Words = HashSet<&'static str>;

fn words(list: &'static str) -> Words {
    list.split_whitespace().collect()
}

static SVG: LazyLock<Words> = LazyLock::new(|| words(SVG_TAGS));
static PAINT_NAMES: LazyLock<Words> = LazyLock::new(|| words(PAINT));
static PROPERTIES: LazyLock<Words> = LazyLock::new(|| &words(CSS_ONLY) | &words(PAINT));
static SELECTOR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A[\w.#>+~\s-]+\z").expect("固定的規則"));
static FRAGMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A#[\w:.-]+\z").expect("固定的規則"));

/// 不能連到外面、也不能執行程式的值。
fn is_safe(tokens: &[Token], depth: usize) -> bool {
    depth <= 16
        && tokens.iter().all(|token| match token {
            Token::Url(value) => FRAGMENT.is_match(value),
            Token::Function(name, inner) if name.eq_ignore_ascii_case("url") => {
                let mut inner = inner.iter().filter(|token| !matches!(token, Token::Space(_)));
                matches!((inner.next(), inner.next()), (Some(Token::Text(value)), None) if FRAGMENT.is_match(value))
            }
            Token::Function(name, inner) => FUNCTIONS.contains(&name.to_ascii_lowercase().as_str()) && is_safe(inner, depth + 1),
            Token::Comment | Token::At | Token::Range(..) | Token::Block(..) | Token::Wrong(_) => false,
            _ => true,
        })
}

fn safe_declarations(tokens: Vec<Token>, variables: bool) -> String {
    let mut out = String::new();
    for item in css::declarations(tokens) {
        let allowed = if variables { item.name.starts_with("--") } else { PROPERTIES.contains(item.name.to_ascii_lowercase().as_str()) };
        if allowed && is_safe(&item.value, 0) {
            item.write(&mut out);
        }
    }
    out
}

fn styles(body: &str) -> String {
    let mut rules = Vec::new();
    for block in markup::style_blocks(body) {
        for (before, content) in css::rules(&block) {
            let mut selector = String::new();
            css::write(&before, &mut selector);
            let selector = selector.trim();
            let (selector, declarations) = if selector == ":root" {
                (selector.to_string(), safe_declarations(content, true))
            } else if selector.split(',').all(|part| SELECTOR.is_match(part.trim())) {
                (format!(":is({selector}):is(.public-html-body *)"), safe_declarations(content, false))
            } else {
                continue;
            };
            if !declarations.is_empty() {
                rules.push(format!("{selector}{{{declarations}}}"));
            }
        }
    }
    rules.join("\n").replace('<', "\\3c ")
}

fn clean_attribute<'a>(tag: &str, name: &str, value: &'a str) -> Option<Cow<'a, str>> {
    if name == "style" {
        let kept = safe_declarations(css::tokens(value, true), false);
        return (!kept.is_empty()).then_some(Cow::Owned(kept));
    }
    if SVG.contains(tag)
        && ((name == "href" && !FRAGMENT.is_match(value)) || (PAINT_NAMES.contains(name) && !is_safe(&css::tokens(value, false), 0)))
    {
        return None;
    }
    Some(Cow::Borrowed(value))
}

static CLEANER: LazyLock<ammonia::Builder<'static>> = LazyLock::new(|| {
    let svg = &(&words(SVG_ATTRIBUTES) | &words(PAINT)) | &words("style");
    let mut attributes: HashMap<&str, Words> = SVG.iter().map(|tag| (*tag, svg.clone())).collect();
    attributes.entry("use").or_default().insert("href");
    attributes.insert("a", words("href"));
    attributes.insert("td", words("colspan rowspan"));
    attributes.insert("th", words("colspan rowspan scope"));
    let mut cleaner = ammonia::Builder::default();
    cleaner
        .tags(&words(HTML_TAGS) | &SVG)
        .tag_attributes(attributes)
        .generic_attributes(words("id class role aria-label aria-labelledby aria-describedby title style"))
        .attribute_filter(clean_attribute)
        .clean_content_tags(words("script style iframe object math template head title foreignObject"))
        .url_schemes(words("http https mailto"));
    cleaner
});

pub fn reading_copy(body: &str) -> String {
    let cleaned = CLEANER.clean(body).to_string();
    match styles(body) {
        styles if styles.is_empty() => cleaned,
        styles => format!("<style>{styles}</style>\n{cleaned}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_can_run_or_reach_another_site() {
        let page = "<style>p{color:red;background:url(//x.y)} @import 'x'; a:hover{color:red} :root{--a:1;color:red}</style>\
            <p onclick=x style='color:blue;position:fixed'>1</p><script>x</script><a href='javascript:x'>2</a><svg><use href='//x'/><path fill='url(#a)' stroke='url(x)'/></svg>";
        let copy = reading_copy(page);
        assert!(
            copy.starts_with("<style>:is(p):is(.public-html-body *){color:red;}\n:root{--a:1;}</style>\n<p style=\"color:blue;\">1</p>"),
            "{copy}"
        );
        for bad in ["script", "javascript", "x.y", "onclick", "//x", "fixed"] {
            assert!(!copy.contains(bad), "{bad}: {copy}");
        }
    }

    #[test]
    fn very_deep_styles_do_not_overflow() {
        reading_copy(&format!("<style>a{{color:{}</style>", "(".repeat(500_000)));
        reading_copy(&format!("<style>{}</style>", "a{".repeat(500_000)));
    }

    /// contract-tests/html.sh 會準備好 Django 的答案再執行這個測試。
    #[test]
    #[ignore = "需要對照用的 Django"]
    fn same_as_django() {
        let cases = std::fs::read(std::env::var("HTML_CASES").expect("HTML_CASES")).expect("讀取樣本");
        let cases: Vec<serde_json::Value> = serde_json::from_slice(&cases).expect("樣本格式");
        let mut wrong = 0;
        for case in &cases {
            let source = case["source"].as_str().unwrap_or_default();
            for (name, ours) in [("text", markup::visible_text(source)), ("copy", reading_copy(source))] {
                if case[name] != ours.as_str() {
                    wrong += 1;
                    if wrong <= 12 {
                        println!("{name} {source:?}\n  Django {}\n  Rust   {ours:?}", case[name]);
                    }
                }
            }
        }
        assert_eq!(wrong, 0, "{} 個樣本", cases.len());
        println!("{} 個樣本完全相同", cases.len());
    }
}
