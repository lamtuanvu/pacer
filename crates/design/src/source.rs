//! A design system source in the repository and the two adapters that read one (`system/source.ts`,
//! `adapter-pacer.ts`, `adapter-css-vars.ts`), tried in this order: pacer's own schema is exact, so it
//! goes before the general one.
use crate::{
    access::Folder,
    js::{self, compare, entries},
    tokens::{Sizes, Tokens, safe_value, to_number, valid_name},
};
use pacer_js_json::js_semantics::trim;
use pacer_plugin_ops::bundled::BuiltinCaps;
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

/// Css files read, how far below the source folder, and how many folders are looked into. Links, dot
/// folders and node_modules are not entered.
const FILES_MAX: usize = 20;
const DEPTH_MAX: usize = 4;
const FOLDERS_MAX: usize = 100;

#[derive(Default)]
pub struct Read {
    pub tokens: Tokens,
    /// Component geometry that is not a scale; kept in tokens.json and tokens.css only.
    pub sizes: Sizes,
    pub components_css: Option<String>,
    pub rules: Option<String>,
    /// Names the source holds that tokens.json cannot, so were left out.
    pub skipped: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Adapter {
    Pacer,
    CssVars,
}

type Caps<'a> = &'a mut dyn BuiltinCaps;

/// The adapter that recognises the folder.
pub async fn detect(files: &Folder, caps: Caps<'_>) -> Result<Option<Adapter>, String> {
    if load(files, caps).await?.is_some() {
        return Ok(Some(Adapter::Pacer));
    }
    let declared = declared(files, caps).await?;
    Ok((!declared.light.is_empty()).then_some(Adapter::CssVars))
}

fn sha(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

impl Adapter {
    /// The files `read` depends on.
    async fn inputs(self, files: &Folder, caps: Caps<'_>) -> Result<Vec<String>, String> {
        let (mut inputs, optional): (Vec<String>, &[&str]) = match self {
            Self::Pacer => (vec!["tokens.json".into()], &["components.css", "RULES.md"]),
            Self::CssVars => (css_files(files, caps).await?, &["RULES.md"]),
        };
        for path in optional {
            if files.read(caps, path).await?.is_some() {
                inputs.push((*path).to_owned());
            }
        }
        Ok(inputs)
    }

    /// A hash of everything the adapter reads: it changes when a token, the component CSS or the rules do.
    pub async fn hash(self, files: &Folder, caps: Caps<'_>) -> Result<String, String> {
        let mut inputs = self.inputs(files, caps).await?;
        inputs.sort_by(|a, b| compare(a, b));
        let id = match self {
            Self::Pacer => "pacer",
            Self::CssVars => "css-vars",
        };
        let mut parts = vec![id.to_owned()];
        for path in inputs {
            let text = files.read(caps, &path).await?.unwrap_or_default();
            parts.push(format!("{path}\0{}", sha(&text)));
        }
        Ok(sha(&parts.join("\n")))
    }

    pub async fn read(self, files: &Folder, caps: Caps<'_>) -> Result<Read, String> {
        let mut read = match self {
            Self::Pacer => {
                let json = load(files, caps)
                    .await?
                    .ok_or("tokens.json is not in pacer's design system schema")?;
                from_pacer(&json)
            }
            Self::CssVars => {
                let declared = declared(files, caps).await?;
                if declared.light.is_empty() {
                    return Err(
                        "no custom properties on :root in the css files of this folder".into(),
                    );
                }
                from_css(&declared)
            }
        };
        read.components_css = files.read(caps, "components.css").await?;
        let own = files.read(caps, "RULES.md").await?;
        read.rules = match self {
            Self::CssVars => own,
            Self::Pacer => {
                let parts = [own, read.rules.take()];
                let parts: Vec<_> = parts
                    .into_iter()
                    .flatten()
                    .filter(|p| !p.is_empty())
                    .collect();
                (!parts.is_empty()).then(|| parts.join("\n\n"))
            }
        };
        Ok(read)
    }
}

/// `tokens.json` in pacer's schema (`app/src/ds/tokens.json`), or `None`.
async fn load(files: &Folder, caps: Caps<'_>) -> Result<Option<Value>, String> {
    let text = files.read(caps, "tokens.json").await?;
    let json = text.and_then(|text| serde_json::from_str::<Value>(&text).ok());
    Ok(json.filter(|json| json["color"]["tokens"].is_array()))
}

fn records(value: &Value) -> impl Iterator<Item = &Map<String, Value>> {
    let items = value.as_array().into_iter().flatten();
    items.filter_map(Value::as_object)
}

/// An absolute pixel size; relative units, negative offsets and `calc()` have no place in a scale.
fn pixels(value: Option<&Value>) -> Option<f64> {
    let text = trim(value?.as_str()?);
    let digits = text.strip_suffix("px")?;
    let ok = digits.starts_with(|c: char| c.is_ascii_digit());
    ok.then(|| to_number(&json!(text), "size").ok()).flatten()
}

/// The tokens of pacer's own schema; `rules` holds only what is generated from them.
fn from_pacer(json: &Value) -> Read {
    let mut out = Read::default();
    let mut usage = Vec::new();
    // A name that is not a legal token name is left out and reported; so is a value that may not be
    // written to CSS.
    for token in records(&json["color"]["tokens"]) {
        let name = js::string(token.get("name"));
        let color = || {
            let value = token.get("value");
            let (light, dark) = match value.and_then(Value::as_object) {
                Some(pair) => (pair.get("light"), pair.get("dark")),
                None => (value, None),
            };
            let mut color = json!({"light": safe_value(light, &name)?});
            if dark.is_some() {
                color["dark"] = json!(safe_value(dark, &format!("{name} (dark)"))?);
            }
            Ok::<_, String>(color)
        };
        match color() {
            Ok(color) if valid_name(&name) => {
                if let Some(text) = token.get("usage").and_then(Value::as_str) {
                    usage.push(format!("- `{name}`: {text}"));
                }
                out.tokens.color.insert(name, color);
            }
            _ => out.skipped.push(name),
        }
    }
    let mut keep =
        |into: &mut Map<String, Value>, name: String, value: Option<&Value>| match safe_value(
            value, &name,
        ) {
            Ok(value) if valid_name(&name) => {
                into.insert(name, json!(value));
            }
            _ => out.skipped.push(name),
        };
    if let Some(families) = json["type"]["families"].as_object() {
        for (name, value) in entries(families) {
            keep(&mut out.tokens.font_family, name.clone(), Some(value));
        }
    }
    for (group, into) in [
        ("shadow", &mut out.tokens.shadow),
        ("motion", &mut out.tokens.motion),
        ("size", &mut out.sizes),
    ] {
        for token in records(&json[group]["tokens"]) {
            keep(into, js::string(token.get("name")), token.get("value"));
        }
    }
    for group in records(&json["type"]["groups"]) {
        for style in records(group.get("styles").unwrap_or(&Value::Null)) {
            out.tokens.font_size.extend(pixels(style.get("fontSize")));
            out.tokens
                .line_height
                .extend(pixels(style.get("lineHeight")));
            let weight = style.get("fontWeight").and_then(Value::as_f64);
            out.tokens.font_weight.extend(weight);
        }
    }
    let scale =
        |group: &str| records(&json[group]["tokens"]).filter_map(|t| pixels(t.get("value")));
    out.tokens.space.extend(scale("spacing"));
    out.tokens.radius.extend(scale("radius"));
    out.tokens.tidy();
    let mut rules = Vec::new();
    if !usage.is_empty() {
        rules.push(format!("## Colour tokens\n\n{}\n", usage.join("\n")));
    }
    if !out.sizes.is_empty() {
        let list: Vec<String> = entries(&out.sizes)
            .into_iter()
            .map(|(name, value)| format!("- `{name}`: {}", value.as_str().unwrap_or_default()))
            .collect();
        rules.push(format!(
            "## Component sizes\n\nThese lengths belong to components (control heights, panel widths) and are not part of the spacing scale. Use them through `--size-<name>` in tokens.css, only for the component they are named for:\n\n{}\n",
            list.join("\n")
        ));
    }
    out.rules = (!rules.is_empty()).then(|| rules.join("\n\n"));
    out
}

struct Block {
    prelude: String,
    declarations: Vec<(String, String)>,
    children: Vec<Block>,
}

fn declarations(body: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut add = |part: &str| {
        if let Some((name, value)) = part.split_once(':').filter(|(name, _)| !name.is_empty()) {
            out.push((trim(name).to_owned(), trim(value).to_owned()));
        }
    };
    let (mut depth, mut quote, mut start) = (0usize, None, 0);
    for (i, c) in body.bytes().enumerate() {
        match (quote, c) {
            (Some(q), _) if q == c => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(c),
            (None, b'(') => depth += 1,
            (None, b')') => depth = depth.saturating_sub(1),
            (None, b';') if depth == 0 => {
                add(&body[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    add(&body[start..]);
    out
}

/// Blocks of a stylesheet. Only the at-rules that hold rules are entered.
fn blocks(css: &str, depth_left: usize) -> Vec<Block> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(open) = css[i..].find('{').map(|at| i + at) {
        let (mut depth, mut end) = (1usize, css.len());
        for (at, c) in css.bytes().enumerate().skip(open + 1) {
            match c {
                b'{' => depth += 1,
                b'}' => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                end = at;
                break;
            }
        }
        let junk = |c: char| c.is_whitespace() || c == '\u{feff}' || matches!(c, ';' | '}');
        let prelude = trim(css[i..open].trim_start_matches(junk)).to_owned();
        let body = &css[open + 1..end];
        let nests = NESTS.is_match(&prelude);
        out.push(Block {
            declarations: if nests { vec![] } else { declarations(body) },
            children: if nests && depth_left > 0 {
                blocks(body, depth_left - 1)
            } else {
                vec![]
            },
            prelude,
        });
        i = (end + 1).min(css.len());
    }
    out
}

#[allow(clippy::unwrap_used)] // Constant patterns, compiled by the tests.
fn pattern(text: &str) -> Regex {
    Regex::new(text).unwrap()
}
static COMMENT: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?s)/\*.*?\*/"));
static NESTS: LazyLock<Regex> = LazyLock::new(|| pattern(r"^@(?i:media|supports|layer)(?-u:\b)"));
static DARK: LazyLock<Regex> =
    LazyLock::new(|| pattern(r#"(?i)\.theme-dark|\.dark(?-u:\b)|\[data-theme=["']?dark["']?\]"#));
static ROOT: LazyLock<Regex> = LazyLock::new(|| pattern(r"^(?i::root|html|body)(?-u:\b)"));
static DARK_MEDIA: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?i)prefers-color-scheme\s*:\s*dark"));
static VAR: LazyLock<Regex> = LazyLock::new(|| pattern(r"^var\(\s*--([A-Za-z0-9_-]+)\s*\)$"));
static COLOR: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"^(?i:#[0-9a-f]{3,8}|(?:rgb|rgba|hsl|hsla|hwb|lab|lch|oklab|oklch|color|color-mix)\(.+\)|transparent|white|black|currentcolor)$",
    )
});
static FONT_SIZE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"font-?size|^text-(?:xs|sm|md|base|lg|xl|[0-9])|^fs-"));
static FONT_WEIGHT: LazyLock<Regex> = LazyLock::new(|| pattern(r"font-?weight|^fw-"));
static LINE_HEIGHT: LazyLock<Regex> = LazyLock::new(|| pattern(r"line-?height|leading"));
static SPACE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^(?:space|spacing|gap|sp)(?:-|$)|-(?:space|spacing|gap)$"));

/// Custom properties by name, in the order they were first declared.
#[derive(Default)]
struct Declared {
    light: Map<String, Value>,
    dark: Map<String, Value>,
}

fn walk(blocks: &[Block], dark: bool, found: &mut Declared) {
    for block in blocks {
        let dark = dark || DARK_MEDIA.is_match(&block.prelude);
        if !block.children.is_empty() {
            walk(&block.children, dark, found);
            continue;
        }
        let own_dark = DARK.is_match(&block.prelude);
        let root = block
            .prelude
            .split(',')
            .any(|part| ROOT.is_match(trim(part)) || DARK.is_match(part));
        if block.prelude.starts_with('@') || !root {
            continue;
        }
        let into = if dark || own_dark {
            &mut found.dark
        } else {
            &mut found.light
        };
        for (name, value) in &block.declarations {
            if let Some(name) = name.strip_prefix("--").filter(|_| !value.is_empty()) {
                into.insert(name.to_owned(), json!(value));
            }
        }
    }
}

/// `var(--other)` followed within the same scope (a few hops); anything still unresolved is dropped.
fn resolve_var(
    value: &str,
    own: &Map<String, Value>,
    fallback: &Map<String, Value>,
) -> Option<String> {
    let mut current = value.to_owned();
    for _ in 0..5 {
        let Some(found) = VAR.captures(&current) else {
            return (!current.contains("var(")).then_some(current);
        };
        let next = own.get(&found[1]).or_else(|| fallback.get(&found[1]))?;
        current = next.as_str()?.to_owned();
    }
    None
}

fn classify(name: &str, value: String, tokens: &mut Tokens, skipped: &mut Vec<String>) {
    let mut named = |into: &mut Map<String, Value>, key: &str, entry: Value| {
        if valid_name(key) {
            into.insert(key.to_owned(), entry);
        } else {
            skipped.push(name.to_owned());
        }
    };
    let lower = name.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| lower.contains(w));
    let number = to_number(&json!(value), "value").ok();
    match number {
        Some(n) if FONT_SIZE.is_match(&lower) => tokens.font_size.push(n),
        Some(n) if FONT_WEIGHT.is_match(&lower) => tokens.font_weight.push(n),
        Some(n) if LINE_HEIGHT.is_match(&lower) => tokens.line_height.push(n),
        Some(n) if SPACE.is_match(&lower) => tokens.space.push(n),
        Some(n) if has(&["radius", "rounded"]) => tokens.radius.push(n),
        _ if has(&["shadow", "elevation"]) => named(&mut tokens.shadow, name, json!(value)),
        _ if has(&["motion", "duration", "ease", "timing", "transition"]) => {
            named(&mut tokens.motion, name, json!(value));
        }
        None if has(&["font", "family"]) => {
            let key = name.strip_prefix("font-").unwrap_or(name);
            named(&mut tokens.font_family, key, json!(value));
        }
        None if COLOR.is_match(&value) => {
            named(&mut tokens.color, name, json!({"light": value}));
        }
        _ => {}
    }
}

/// The css files of the source, in subfolders too, sorted, at most [`FILES_MAX`].
async fn css_files(files: &Folder, caps: Caps<'_>) -> Result<Vec<String>, String> {
    let mut found = Vec::new();
    let mut looked = 0;
    // Deepest first and in name order, as a recursive walk goes.
    let mut waiting = vec![(String::new(), 0)];
    while let Some((dir, depth)) = waiting.pop() {
        looked += 1;
        if looked > FOLDERS_MAX {
            break;
        }
        let mut entries = files.list(caps, &dir).await?;
        entries.sort_by(|a, b| compare(&a.name, &b.name));
        let mut below = Vec::new();
        for entry in entries {
            let path = if dir.is_empty() {
                entry.name.clone()
            } else {
                format!("{dir}/{}", entry.name)
            };
            let skipped = entry.name.starts_with('.') || entry.name == "node_modules";
            if entry.kind == "file" && entry.name.to_lowercase().ends_with(".css") {
                found.push(path);
            } else if entry.kind == "directory" && depth < DEPTH_MAX && !skipped {
                below.push((path, depth + 1));
            }
        }
        waiting.extend(below.into_iter().rev());
    }
    found.sort_by(|a, b| compare(a, b));
    found.truncate(FILES_MAX);
    Ok(found)
}

async fn declared(files: &Folder, caps: Caps<'_>) -> Result<Declared, String> {
    let mut found = Declared::default();
    for path in css_files(files, caps).await? {
        let text = files.read(caps, &path).await?.unwrap_or_default();
        walk(
            &blocks(&COMMENT.replace_all(&text, ""), 4),
            false,
            &mut found,
        );
    }
    Ok(found)
}

fn from_css(found: &Declared) -> Read {
    let mut out = Read::default();
    for (name, raw) in &found.light {
        let raw = raw.as_str().unwrap_or_default();
        let Some(value) = resolve_var(raw, &found.light, &found.light) else {
            continue;
        };
        match safe_value(Some(&json!(value)), name) {
            Ok(value) => classify(name, value, &mut out.tokens, &mut out.skipped),
            Err(_) => out.skipped.push(name.clone()),
        }
    }
    for (name, raw) in &found.dark {
        let Some(base) = out.tokens.color.get_mut(name) else {
            continue;
        };
        let raw = raw.as_str().unwrap_or_default();
        let value = resolve_var(raw, &found.dark, &found.light).map(|value| json!(value));
        if let Ok(value) = safe_value(value.as_ref(), name) {
            base["dark"] = json!(value);
        }
    }
    out.tokens.tidy();
    out.skipped.sort_by(|a, b| compare(a, b));
    out.skipped.dedup();
    out
}
