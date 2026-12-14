//! Byte-preserving markup defusing and first-script placement, ported from guard.ts.
use lol_html::{RewriteStrSettings, element, html_content::ContentType, rewrite_str};
use regex::Regex;
use std::sync::LazyLock;
static LINK: LazyLock<Result<Regex, regex::Error>> =
    LazyLock::new(|| Regex::new(r"(?i)<link([\t\n\x0b\x0c\r \x{a0}/>])"));
static ATTR: LazyLock<Result<Regex, regex::Error>> =
    LazyLock::new(|| Regex::new(r"(?i)(srcdoc|shadowrootmode)([\t\n\x0b\x0c\r \x{a0}]*=)"));
static QUOT: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| Regex::new("(?i)&quot;"));
static AMP: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| Regex::new("(?i)&amp;"));
// Markup is represented as Latin-1, so only these ECMAScript whitespace
// characters can occur here (Rust also treats U+0085 as whitespace).
fn js_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r' | '\u{a0}')
}
fn attr(s: &str) -> String {
    let mut out = String::new();
    for (i, c) in s.char_indices() {
        if c == '&' {
            let tail = &s[i + 1..];
            let word = tail
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                .count();
            if !tail.starts_with('#') && !(word > 0 && tail.as_bytes().get(word) == Some(&b';')) {
                out.push_str("&amp;");
                continue;
            }
        }
        if c == '"' {
            out.push_str("&quot;");
        } else {
            out.push(c);
        }
    }
    out
}
fn spell(s: &str) -> String {
    format!("{}\\u00{:x}", &s[..s.len() - 1], s.as_bytes()[s.len() - 1])
}
fn css_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        if matches!(c, '"' | '\\' | '<' | '>') || c <= '\x1f' {
            out.push_str(&format!("\\{:x} ", c as u32));
        } else {
            out.push(c);
        }
    }
    out.push('"');
    out
}
fn defuse(html: &str) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let link = LINK.as_ref().map_err(Clone::clone)?;
    let attrs = ATTR.as_ref().map_err(Clone::clone)?;
    let quot = QUOT.as_ref().map_err(Clone::clone)?;
    let amp = AMP.as_ref().map_err(Clone::clone)?;
    let html = if link.is_match(html) {
        rewrite_str(
            html,
            RewriteStrSettings {
                element_content_handlers: vec![element!("link", |e| {
                    if e.namespace_uri() != "http://www.w3.org/1999/xhtml" {
                        return Ok(());
                    }
                    let rel = e.get_attribute("rel").unwrap_or_default().to_lowercase();
                    let href = e.get_attribute("href").unwrap_or_default();
                    let href = href.trim_matches(js_space);
                    let media = if e.has_attribute("disabled") {
                        Some("not all".into())
                    } else {
                        e.get_attribute("media")
                    };
                    e.set_tag_name("meta")?;
                    let rel: Vec<_> = rel.split(js_space).collect();
                    if !href.is_empty()
                        && rel.contains(&"stylesheet")
                        && !rel.contains(&"alternate")
                    {
                        // Bun's HTMLRewriter returns the attribute's entity text; decode its three
                        // explicit entities before CSS escaping, in the same order as TypeScript.
                        let href = quot.replace_all(href, "\"").replace("&#39;", "'");
                        let href = amp.replace_all(&href, "&");
                        let media = media
                            .map(|s| format!(" media=\"{}\"", attr(&s)))
                            .unwrap_or_default();
                        e.after(
                            &format!(
                                "<style data-pacer-sheet{media}>@import {};</style>",
                                css_string(&href)
                            ),
                            ContentType::Html,
                        );
                    }
                    Ok(())
                })],
                ..Default::default()
            },
        )
        .unwrap_or_else(|_| {
            // Match TS's HTMLRewriter failure fallback, then apply both text
            // defusers below so no active link/srcdoc/shadow-root markup remains.
            link.replace_all(html, |c: &regex::Captures<'_>| format!("<meta{}", &c[1]))
                .into_owned()
        })
    } else {
        html.into()
    };
    let html = link.replace_all(&html, |c: &regex::Captures<'_>| {
        let name = &c[0][..5];
        format!(
            "{}{}",
            if name == "<Link" {
                "< Link".into()
            } else {
                spell(name)
            },
            &c[1]
        )
    });
    Ok(attrs
        .replace_all(&html, |c: &regex::Captures<'_>| {
            format!("{}{}", spell(&c[1]), &c[2])
        })
        .into_owned())
}
fn whitespace(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | 12 | b'\r')
}
fn head_offset(p: &[u8]) -> usize {
    let bom = if p.starts_with(&[0xef, 0xbb, 0xbf]) {
        3
    } else {
        0
    };
    let mut i = bom;
    loop {
        while i < p.len() && whitespace(p[i]) {
            i += 1;
        }
        if !p[i..].starts_with(b"<!--") {
            break;
        }
        if p[i + 4..].starts_with(b">") {
            i += 5;
            continue;
        }
        if p[i + 4..].starts_with(b"->") {
            i += 6;
            continue;
        }
        let Some(end) = (i + 4..p.len())
            .find(|at| p[*at..].starts_with(b"-->") || p[*at..].starts_with(b"--!>"))
        else {
            return bom;
        };
        i = end + if p[end..].starts_with(b"--!>") { 4 } else { 3 };
    }
    if p.len() <= i + 9
        || !p[i..i + 9].eq_ignore_ascii_case(b"<!doctype")
        || !(whitespace(p[i + 9]) || p[i + 9] == b'>')
    {
        return bom;
    }
    p[i..]
        .iter()
        .position(|b| *b == b'>')
        .map_or(bom, |n| i + n + 1)
}
pub fn with_scripts(
    html: &[u8],
    theme: Option<&str>,
) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
    let decoded;
    let html = if html.starts_with(&[0xff, 0xfe]) || html.starts_with(&[0xfe, 0xff]) {
        let le = html[0] == 0xff;
        let input = &html[2..];
        let word = |c: &[u8]| {
            if le {
                u16::from_le_bytes([c[0], c[1]])
            } else {
                u16::from_be_bytes([c[0], c[1]])
            }
        };
        let words = input.as_chunks::<2>().0.iter().map(|c| word(c.as_slice()));
        let mut text: String = char::decode_utf16(words)
            .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect();
        // WHATWG TextDecoder emits one error at EOF even when both a high
        // surrogate and a partial code unit are pending.
        if input.len() % 2 == 1 {
            let complete = input.len() - 1;
            let pending_high =
                complete >= 2 && (0xd800..=0xdbff).contains(&word(&input[complete - 2..complete]));
            if !pending_high {
                text.push(char::REPLACEMENT_CHARACTER);
            }
        }
        decoded = text.into_bytes();
        &decoded
    } else {
        html
    };
    let at = head_offset(html);
    let tail: String = html[at..].iter().map(|b| char::from(*b)).collect();
    let tail = defuse(&tail)?;
    let mut out = html[..at].to_vec();
    out.extend_from_slice(b"<script>");
    out.extend_from_slice(include_bytes!("../assets/guard.js"));
    out.extend_from_slice(b"</script><script>");
    out.extend_from_slice(include_bytes!("../assets/bridge.js"));
    out.extend_from_slice(b"</script>");
    if let Some(theme @ ("light" | "dark")) = theme {
        out.extend_from_slice(format!("<script>new MutationObserver(function(_,o){{if(!document.body)return;o.disconnect();var r=document.documentElement;r.classList.remove(\"theme-light\",\"theme-dark\");r.classList.add(\"theme-{theme}\");r.style.colorScheme=\"{theme}\"}}).observe(document,{{childList:true,subtree:true}})</script>").as_bytes());
    }
    out.extend(tail.chars().map(|c| c as u8));
    Ok(out)
}
