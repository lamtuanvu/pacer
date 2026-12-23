//! The token set of a design system and its file format (`system/tokens.ts`, `system/css.ts`): the Design
//! Tokens format (`$value`, `$type`), groups flattened with dots. A colour has a light value and maybe a
//! dark one. Scales are plain numbers: the board checks ask "is this value in the scale", not its name.
use crate::js::{self, compare, entries};
use pacer_js_json::{js_semantics::trim, number_string};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;

const TOKENS_MAX: usize = 5000;
const DEPTH_MAX: usize = 8;
const ALIAS_DEPTH_MAX: usize = 32;
/// Names that mean something to JavaScript: never a token or group name, whoever reads the file.
const RESERVED: [&str; 6] = [
    "__proto__",
    "constructor",
    "prototype",
    "toString",
    "valueOf",
    "hasOwnProperty",
];

#[allow(clippy::unwrap_used)] // Constant patterns, compiled by the tests.
fn pattern(text: &str) -> Regex {
    Regex::new(text).unwrap()
}

/// A value ends up in CSS the board loads: nothing that closes a declaration or a block, opens markup,
/// imports or fetches. Matched against the value in ASCII lower case.
static UNSAFE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"[;{}<>\\\x00-\x1f]|/\*|//|@import|https?:|(?:^|[^a-z0-9_])(?:-[a-z]+-)?(?:url|image-set|image|src|cross-fade|expression)[\s\x{feff}]*\(",
    )
});
static LENGTH: LazyLock<Regex> = LazyLock::new(|| pattern(r"^(-?[0-9]+(?:\.[0-9]+)?)(px|rem)?$"));

/// What is wrong with a token or a value: the text a person reads.
pub type TokenError = String;

/// Lengths a source names that are not scales: written to tokens.json and tokens.css, never checked.
pub type Sizes = Map<String, Value>;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tokens {
    /// `{light, dark?}` by name.
    pub color: Map<String, Value>,
    pub font_family: Map<String, Value>,
    pub font_size: Vec<f64>,
    pub font_weight: Vec<f64>,
    pub line_height: Vec<f64>,
    pub space: Vec<f64>,
    pub radius: Vec<f64>,
    pub shadow: Map<String, Value>,
    pub motion: Map<String, Value>,
}

fn segment(part: &str) -> bool {
    let b = part.as_bytes();
    (1..=64).contains(&b.len())
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        && !RESERVED.contains(&part)
}

/// A token name (dots join groups): every part follows the grammar, and none is reserved.
pub fn valid_name(name: &str) -> bool {
    name.split('.').all(segment)
}

fn quotes_balanced(value: &str) -> bool {
    let mut open = None;
    for c in value.chars() {
        match open {
            Some(quote) if quote == c => open = None,
            None if c == '"' || c == '\'' => open = Some(c),
            _ => {}
        }
    }
    open.is_none()
}

pub fn safe_value(value: Option<&Value>, at: &str) -> Result<String, TokenError> {
    let text = value
        .and_then(Value::as_str)
        .filter(|t| !trim(t).is_empty() && t.encode_utf16().count() <= 300)
        .ok_or_else(|| format!("{at}: expected a short text value"))?;
    if UNSAFE.is_match(&text.to_ascii_lowercase()) || !quotes_balanced(text) {
        return Err(format!(
            "{at}: the value contains characters that are not allowed in a token (unbalanced quotes, a url or other fetch, a comment or a block)"
        ));
    }
    Ok(trim(text).to_owned())
}

/// `16`, `"16"`, `"16px"`, `"1rem"` or `{value: 16, unit: "px"}` as pixels (a unitless line height stays
/// as it is).
pub fn to_number(value: &Value, at: &str) -> Result<f64, TokenError> {
    let of_text = |text: &str| {
        let found = LENGTH.captures(trim(text))?;
        let n: f64 = found[1].parse().ok()?;
        Some(if found.get(2).is_some_and(|u| u.as_str() == "rem") {
            n * 16.0
        } else {
            n
        })
    };
    let of = |raw: &Value| match raw {
        Value::Number(n) => n.as_f64(),
        Value::String(text) => of_text(text),
        _ => None,
    };
    let n = match value.as_object() {
        Some(o) if o.contains_key("value") && o.get("unit") == Some(&json!("rem")) => {
            of_text(&format!("{}rem", js::string(o.get("value"))))
        }
        Some(o) if o.contains_key("value") => of(&o["value"]),
        _ => of(value),
    };
    n.filter(|n| (0.0..=100_000.0).contains(n))
        .ok_or_else(|| format!("{at}: expected a non-negative number of pixels"))
}

fn to_weight(value: &Value, at: &str) -> Result<f64, TokenError> {
    let named = value.as_str().map(|t| trim(t).to_lowercase());
    let n = match named.as_deref() {
        Some("thin") => 100.0,
        Some("extralight") => 200.0,
        Some("light") => 300.0,
        Some("normal" | "regular") => 400.0,
        Some("medium") => 500.0,
        Some("semibold") => 600.0,
        Some("bold") => 700.0,
        Some("extrabold") => 800.0,
        Some("black") => 900.0,
        _ => to_number(value, at)?,
    };
    if !(1.0..=1000.0).contains(&n) {
        return Err(format!("{at}: a font weight is 1 to 1000"));
    }
    Ok(n)
}

#[derive(Clone)]
struct Raw {
    value: Value,
    dark: Option<Value>,
}

/// Tokens by dotted path, in the order they were met.
#[derive(Default)]
struct All {
    order: Vec<String>,
    by_path: std::collections::HashMap<String, Raw>,
}

fn collect(node: &Value, path: &mut Vec<String>, out: &mut All) -> Result<(), TokenError> {
    let at = path.join(".");
    if path.len() > DEPTH_MAX {
        return Err(format!("{at}: groups are nested at most {DEPTH_MAX} deep"));
    }
    let Some(map) = node.as_object() else {
        let at = if at.is_empty() { "tokens" } else { &at };
        return Err(format!("{at}: expected an object"));
    };
    if let Some(value) = map.get("$value") {
        if path.is_empty() {
            return Err("a token needs a group name above it".into());
        }
        let dark = map.get("$extensions").and_then(|e| e.get("dark")).cloned();
        let value = value.clone();
        if out
            .by_path
            .insert(at.clone(), Raw { value, dark })
            .is_none()
        {
            out.order.push(at);
        }
        if out.order.len() > TOKENS_MAX {
            return Err(format!("more than {TOKENS_MAX} tokens"));
        }
        return Ok(());
    }
    for (key, child) in entries(map) {
        if key.starts_with('$') {
            continue;
        }
        path.push(key.clone());
        if !segment(key) {
            return Err(format!(
                "{}: names are letters, digits, \"-\" and \"_\" (up to 64), and not a reserved word",
                path.join(".")
            ));
        }
        collect(child, path, out)?;
        path.pop();
    }
    Ok(())
}

fn all(json: &Value) -> Result<All, TokenError> {
    let mut out = All::default();
    collect(json, &mut Vec::new(), &mut out)?;
    Ok(out)
}

/// Follow `{group.name}` aliases to a value, one hop at a time: a chain that is too long, returns to
/// itself or names nothing is an error, so every token costs a bounded number of steps.
fn resolve(
    value: Option<&Value>,
    all: &All,
    origin: &str,
    dark: bool,
) -> Result<Option<Value>, TokenError> {
    let mut seen = vec![origin.to_owned()];
    let mut current = value.cloned();
    loop {
        let target = current
            .as_ref()
            .and_then(Value::as_str)
            .and_then(|text| trim(text).strip_prefix('{')?.strip_suffix('}'))
            .filter(|inner| !inner.is_empty() && !inner.contains(['{', '}']))
            .map(str::to_owned);
        let Some(target) = target else {
            return Ok(current);
        };
        if seen.contains(&target) {
            seen.push(target);
            return Err(format!("alias cycle: {}", seen.join(" -> ")));
        }
        if seen.len() > ALIAS_DEPTH_MAX {
            return Err(format!(
                "{origin}: an alias chain is at most {ALIAS_DEPTH_MAX} aliases long"
            ));
        }
        let Some(raw) = all.by_path.get(&target) else {
            let last = seen.last().map_or("", String::as_str);
            return Err(format!("{last}: alias {{{target}}} names no token"));
        };
        seen.push(target);
        current = match (&raw.dark, raw.value.as_object()) {
            (Some(value), _) if dark => Some(value.clone()),
            (_, Some(pair)) if pair.contains_key("light") => {
                let value = pair.get("dark").filter(|_| dark);
                value.or_else(|| pair.get("light")).cloned()
            }
            _ => Some(raw.value.clone()),
        };
    }
}

/// The group a token's first name stands for.
fn category(group: &str) -> Option<&'static str> {
    let plain: String = group
        .chars()
        .filter(|c| !matches!(c, '-' | '_'))
        .collect::<String>()
        .to_lowercase();
    Some(match plain.as_str() {
        "color" | "colour" | "colors" | "colours" => "color",
        "fontfamily" => "fontFamily",
        "fontsize" => "fontSize",
        "fontweight" => "fontWeight",
        "lineheight" => "lineHeight",
        "space" | "spacing" => "space",
        "radius" | "radii" | "borderradius" => "radius",
        "shadow" | "shadows" => "shadow",
        "motion" | "duration" | "transition" => "motion",
        _ => return None,
    })
}

pub fn parse(json: &Value) -> Result<Tokens, TokenError> {
    let all = all(json)?;
    let mut tokens = Tokens::default();
    for path in &all.order {
        let raw = &all.by_path[path];
        let (group, key) = match path.split_once('.') {
            Some((group, key)) => (group, Some(key.to_owned())),
            None => (path.as_str(), None),
        };
        let Some(category) = category(group) else {
            continue;
        };
        let key =
            key.ok_or_else(|| format!("{path}: a token sits in a group, as \"{group}.name\""))?;
        let value = |value: Option<&Value>, dark| resolve(value, &all, path, dark);
        let text = || safe_value(value(Some(&raw.value), false)?.as_ref(), path);
        let whole = || Ok::<_, TokenError>(value(Some(&raw.value), false)?.unwrap_or_default());
        match category {
            "color" => {
                // An object holding both values, or the light one alone; either part may be an alias.
                let pair = raw.value.as_object().filter(|o| o.contains_key("light"));
                let light = pair.map_or(Some(&raw.value), |p| p.get("light"));
                let dark = pair.map_or(raw.dark.as_ref(), |p| p.get("dark"));
                let light = safe_value(value(light, false)?.as_ref(), path)?;
                let mut color = json!({"light": light});
                if dark.is_some() {
                    let at = format!("{path} (dark)");
                    color["dark"] = json!(safe_value(value(dark, true)?.as_ref(), &at)?);
                }
                tokens.color.insert(key, color);
            }
            "fontFamily" => {
                tokens.font_family.insert(key, json!(text()?));
            }
            "shadow" => {
                tokens.shadow.insert(key, json!(text()?));
            }
            "motion" => {
                tokens.motion.insert(key, json!(text()?));
            }
            "fontWeight" => tokens.font_weight.push(to_weight(&whole()?, path)?),
            "fontSize" => tokens.font_size.push(to_number(&whole()?, path)?),
            "lineHeight" => tokens.line_height.push(to_number(&whole()?, path)?),
            "space" => tokens.space.push(to_number(&whole()?, path)?),
            _ => tokens.radius.push(to_number(&whole()?, path)?),
        }
    }
    tokens.tidy();
    Ok(tokens)
}

/// The `size` group of a tokens file, so a system read back keeps its component lengths.
pub fn parse_sizes(json: &Value) -> Result<Sizes, TokenError> {
    let all = all(json)?;
    let mut sizes = Sizes::new();
    for path in &all.order {
        if let Some(key) = path.strip_prefix("size.") {
            let value = resolve(Some(&all.by_path[path].value), &all, path, false)?;
            sizes.insert(key.to_owned(), json!(safe_value(value.as_ref(), path)?));
        }
    }
    Ok(sizes)
}

/// The names in order, as the generated files list them.
fn sorted(map: &Map<String, Value>) -> Vec<(&String, &Value)> {
    let mut out: Vec<_> = map.iter().collect();
    out.sort_by(|a, b| compare(a.0, b.0));
    out
}

/// A tree of groups from dotted names.
fn group(leaves: impl IntoIterator<Item = (String, Value)>) -> Value {
    let mut root = json!({});
    for (key, leaf) in leaves {
        let mut at = &mut root;
        for part in key.split('.') {
            at = &mut at[part];
            if at.is_null() {
                *at = json!({});
            }
        }
        *at = leaf;
    }
    root
}

/// A fractional value has no `.` in a name: 1.5 is `1_5`.
fn number_name(n: f64) -> String {
    number_string(n).replacen('.', "_", 1)
}

fn ascending(values: &[f64]) -> Vec<f64> {
    let mut out = values.to_vec();
    out.sort_by(f64::total_cmp);
    out
}

fn ident(key: &str) -> String {
    let ok = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
    key.chars().map(|c| if ok(c) { c } else { '-' }).collect()
}

impl Tokens {
    /// Each scale's values once, ascending.
    pub fn tidy(&mut self) {
        for scale in [
            &mut self.font_size,
            &mut self.font_weight,
            &mut self.line_height,
            &mut self.space,
            &mut self.radius,
        ] {
            js::unique(scale);
        }
    }

    /// As `system-read` shows them.
    pub fn show(&self) -> Value {
        json!({"color": self.color, "fontFamily": self.font_family, "fontSize": self.font_size,
            "fontWeight": self.font_weight, "lineHeight": self.line_height, "space": self.space,
            "radius": self.radius, "shadow": self.shadow, "motion": self.motion})
    }

    /// `system/tokens.json`: a Design Tokens document that [`parse`] reads back.
    pub fn file(&self, sizes: &Sizes) -> String {
        let scale = |values: &[f64], kind: &str| {
            group(values.iter().map(|n| {
                let value = json!(format!("{}px", number_string(*n)));
                (number_name(*n), json!({"$type": kind, "$value": value}))
            }))
        };
        let texts = |map: &Map<String, Value>, kind: Option<&str>| {
            group(sorted(map).into_iter().map(|(key, value)| {
                let mut leaf = json!({});
                if let Some(kind) = kind {
                    leaf["$type"] = json!(kind);
                }
                leaf["$value"] = value.clone();
                (key.clone(), leaf)
            }))
        };
        let color = group(sorted(&self.color).into_iter().map(|(key, c)| {
            let mut leaf = json!({"$type": "color", "$value": c["light"]});
            if let Some(dark) = c.get("dark") {
                leaf["$extensions"] = json!({"dark": dark});
            }
            (key.clone(), leaf)
        }));
        let weights = self.font_weight.iter().map(|n| {
            let leaf = json!({"$type": "fontWeight", "$value": n});
            (number_name(*n), leaf)
        });
        let document = json!({
            "color": color,
            "fontFamily": texts(&self.font_family, Some("fontFamily")),
            "fontSize": scale(&self.font_size, "dimension"),
            "fontWeight": group(weights),
            "lineHeight": scale(&self.line_height, "dimension"),
            "space": scale(&self.space, "dimension"),
            "radius": scale(&self.radius, "dimension"),
            "shadow": texts(&self.shadow, Some("shadow")),
            "motion": texts(&self.motion, None),
            // Component geometry of a source: kept for the page, not part of the spacing scale.
            "size": texts(sizes, Some("dimension")),
        });
        format!("{}\n", js::pretty(&document))
    }

    /// `system/tokens.css`: every token as a custom property on `:root`. Dark values apply under
    /// `prefers-color-scheme: dark` (unless the page is `.theme-light`) and under `.theme-dark`.
    pub fn css(&self, sizes: &Sizes) -> String {
        let colors = sorted(&self.color);
        let dark: Vec<_> = colors
            .iter()
            .filter(|(_, c)| c.get("dark").is_some())
            .collect();
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let mut lines = vec![
            "/* Generated from tokens.json. Edit tokens.json, not this file. */".to_owned(),
            ":root {".to_owned(),
        ];
        if !dark.is_empty() {
            lines.push("  color-scheme: light dark;".into());
        }
        for (key, c) in &colors {
            lines.push(format!("  --{}: {};", ident(key), text(&c["light"])));
        }
        let named = |prefix: &str, map: &Map<String, Value>, lines: &mut Vec<String>| {
            for (key, value) in sorted(map) {
                lines.push(format!("  --{prefix}-{}: {};", ident(key), text(value)));
            }
        };
        named("font", &self.font_family, &mut lines);
        for (prefix, values, unit) in [
            ("font-size", &self.font_size, "px"),
            ("font-weight", &self.font_weight, ""),
            ("line-height", &self.line_height, "px"),
            ("space", &self.space, "px"),
            ("radius", &self.radius, "px"),
        ] {
            for n in ascending(values) {
                let (name, n) = (number_name(n), number_string(n));
                lines.push(format!("  --{prefix}-{name}: {n}{unit};"));
            }
        }
        named("shadow", &self.shadow, &mut lines);
        named("motion", &self.motion, &mut lines);
        named("size", sizes, &mut lines);
        lines.push("}".into());
        if !dark.is_empty() {
            let block =
                |selector: &str, value: &str, indent: &str| {
                    let mut out = vec![format!("{indent}{selector} {{")];
                    out.extend(dark.iter().map(|(key, c)| {
                        format!("{indent}  --{}: {};", ident(key), text(&c[value]))
                    }));
                    out.push(format!("{indent}}}"));
                    out
                };
            lines.push("@media (prefers-color-scheme: dark) {".into());
            lines.extend(block(":root:not(.theme-light)", "dark", "  "));
            lines.push("}".into());
            lines.extend(block(".theme-dark", "dark", ""));
            lines.extend(block(".theme-light", "light", ""));
        }
        format!("{}\n", lines.join("\n"))
    }
}
