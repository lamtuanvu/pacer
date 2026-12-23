//! `system-read` and `system-init` (`tools/system-read.ts`, `tools/system-init.ts`): the design system of
//! a canvas project, below its `system/` folder.
use crate::{
    access::{self, Folder},
    js,
    source::detect,
    tokens::{Sizes, Tokens, parse, parse_sizes},
};
use pacer_js_json::js_semantics::trim;
use pacer_plugin_ops::bundled::{self, BuiltinCaps};
use serde_json::{Map, Value, json};

const RULES: &str = "# Design rules

These rules bind every board of this project. Edit them to say what this product looks like.

- Use only the tokens in `tokens.css` (link it from every board): colours as `var(--name)`, sizes, spacing and radii from the scales.
- Use the components in `components/` before writing a new one; copy their classes and markup.
- Text is at least 14px; body text meets 4.5:1 contrast against its background in light and dark.
- Every control has a visible label or an accessible name, and a visible focus state.
- Show the empty, loading and error states of any screen that has data.
- Boards are standard HTML and CSS with local assets only: no network references, no scripts that fetch.
";
const COMPONENTS_CSS: &str = "/* Starter components. They use only tokens.css custom properties. */
.btn { display: inline-flex; align-items: center; gap: var(--space-8); padding: var(--space-8) var(--space-16); border: 1px solid var(--border); border-radius: var(--radius-8); background: var(--surface); color: var(--text); font: var(--font-weight-500) var(--font-size-14)/var(--line-height-20) var(--font-sans); cursor: pointer; }
.btn-primary { background: var(--primary); border-color: var(--primary); color: var(--on-primary); }
.btn:focus-visible { outline: 2px solid var(--primary); outline-offset: 2px; }
.card { padding: var(--space-16); border: 1px solid var(--border); border-radius: var(--radius-12); background: var(--surface); color: var(--text); }
.field { display: grid; gap: var(--space-4); font: var(--font-size-14)/var(--line-height-20) var(--font-sans); color: var(--text); }
.field input { padding: var(--space-8) var(--space-12); border: 1px solid var(--border); border-radius: var(--radius-8); background: var(--bg); color: var(--text); font: inherit; }
";
/// Example markup, one file per component: what an agent copies.
const EXAMPLES: [(&str, &str); 3] = [
    (
        "components/button.html",
        "<button class=\"btn btn-primary\" type=\"button\">Save</button>\n<button class=\"btn\" type=\"button\">Cancel</button>\n",
    ),
    (
        "components/card.html",
        "<section class=\"card\">\n  <h2>Title</h2>\n  <p>Supporting text.</p>\n</section>\n",
    ),
    (
        "components/field.html",
        "<label class=\"field\">Name\n  <input type=\"text\" name=\"name\" />\n</label>\n",
    ),
];

type Input = Map<String, Value>;
type Files = Vec<(&'static str, String)>;

fn map(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// A neutral starter the agent then edits.
fn starter() -> Files {
    let pair = |light: &str, dark: &str| json!({"light": light, "dark": dark});
    let tokens = Tokens {
        color: map(json!({
            "bg": pair("#ffffff", "#0b0b0f"),
            "surface": pair("#f5f5f7", "#17171c"),
            "text": pair("#18181b", "#fafafa"),
            "text-muted": pair("#52525b", "#a1a1aa"),
            "border": pair("#d4d4d8", "#3f3f46"),
            "primary": pair("#1d4ed8", "#93c5fd"),
            "on-primary": pair("#ffffff", "#0b0b0f"),
            "danger": pair("#b91c1c", "#fca5a5"),
        })),
        font_family: map(json!({
            "sans": "system-ui, -apple-system, 'Segoe UI', sans-serif",
            "mono": "ui-monospace, Menlo, Consolas, monospace",
        })),
        font_size: vec![12.0, 14.0, 16.0, 20.0, 24.0, 32.0],
        font_weight: vec![400.0, 500.0, 600.0, 700.0],
        line_height: vec![16.0, 20.0, 24.0, 28.0, 32.0, 40.0],
        space: vec![4.0, 8.0, 12.0, 16.0, 24.0, 32.0, 48.0],
        radius: vec![4.0, 8.0, 12.0, 999.0],
        shadow: map(json!({
            "sm": "0 1px 2px rgb(0 0 0 / .12)",
            "md": "0 4px 12px rgb(0 0 0 / .16)",
        })),
        motion: map(json!({"fast": "120ms", "base": "200ms"})),
    };
    let mut files = files_of(&tokens, &Sizes::new(), None);
    files.push(("components/components.css", COMPONENTS_CSS.to_owned()));
    files.extend(EXAMPLES.map(|(path, text)| (path, text.to_owned())));
    files
}

fn files_of(tokens: &Tokens, sizes: &Sizes, rules: Option<String>) -> Files {
    vec![
        ("tokens.json", tokens.file(sizes)),
        ("tokens.css", tokens.css(sizes)),
        ("RULES.md", rules.unwrap_or_else(|| RULES.to_owned())),
    ]
}

/// `system-read { project }`: the design system of a project, or `{ system: null }` when it has none.
pub async fn read(input: &Input, caps: &mut dyn BuiltinCaps) -> Result<Value, String> {
    let project = access::project(caps, input.get("project")).await?.project;
    let Some(text) = project.read(caps, "system/tokens.json").await? else {
        return Ok(json!({"system": null}));
    };
    let tokens = serde_json::from_str::<Value>(&text)
        .map_err(|e| e.to_string())
        .and_then(|json| parse(&json))
        .map_err(|why| format!("system/tokens.json is not valid: {why}"))?;
    let entries = project.list(caps, "system/components").await?;
    let of = |end: &str| {
        let files = entries.iter().filter(|e| e.kind == "file");
        let names = files.filter_map(|e| Some((e.name.strip_suffix(end)?, &e.name)));
        names
            .map(|(name, file)| (name.to_owned(), format!("system/components/{file}")))
            .collect::<Vec<_>>()
    };
    let components: Vec<Value> = of(".html")
        .into_iter()
        .map(|(name, example)| json!({"name": name, "example": example}))
        .collect();
    let styles: Vec<String> = of(".css").into_iter().map(|(_, path)| path).collect();
    let rules = project.read(caps, "system/RULES.md").await?;
    // The index is the host's to validate.
    let index = project.read(caps, "canvas.json").await?;
    let index: Value = index
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let linked = |key: &str| index["system"][key].as_str();
    let css = project.read(caps, "system/tokens.css").await?;
    Ok(json!({"system": {
        "tokens": tokens.show(),
        "files": {
            "tokens": "system/tokens.json",
            "css": css.map(|_| "system/tokens.css"),
            "rules": rules.as_ref().map(|_| "system/RULES.md"),
        },
        "components": components,
        "styles": styles,
        "rules": rules,
        "source": linked("source"),
        "sourceHash": linked("sourceHash"),
    }}))
}

/// The folder a source is, as a path below the repository: what is recorded in canvas.json and what the
/// host grants again on the next call. The granted tree is the folder `from` named, or its parent when it
/// named a file (the host's own path tells which).
fn source_folder(named: &str, source_root: Option<&str>) -> Result<String, String> {
    let b = named.as_bytes();
    let drive =
        b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    if named.starts_with('/') || drive || named.contains('\\') {
        return Err("from is a path below the repository, such as design/system or tokens/brand.json, not an absolute path".into());
    }
    let parts: Vec<&str> = named
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    if parts.is_empty() || parts.contains(&"..") {
        return Err("from is a path below the repository, without .. segments".into());
    }
    let whole = parts.join("/");
    let whole_is_root = source_root.is_none_or(|root| root.ends_with(&format!("/{whole}")));
    if whole_is_root || parts.len() == 1 {
        return Ok(whole);
    }
    Ok(parts[..parts.len() - 1].join("/"))
}

/// Record (or clear) the linked source in `canvas.json` and give the project this plugin's kind when it
/// names none, keeping every other field.
async fn record_source(
    project: &Folder,
    caps: &mut dyn BuiltinCaps,
    system: Option<&(String, String)>,
) -> Result<(), String> {
    let text = project
        .read(caps, "canvas.json")
        .await?
        .ok_or("the project has no canvas.json")?;
    let mut index = serde_json::from_str::<Value>(&text)
        .ok()
        .filter(Value::is_object)
        .ok_or("canvas.json is not valid JSON")?;
    if let Some(map) = index.as_object_mut() {
        match system {
            Some((source, hash)) => {
                map.insert(
                    "system".into(),
                    json!({"source": source, "sourceHash": hash}),
                );
            }
            // In place, so the other fields keep their order.
            None => {
                map.shift_remove("system");
            }
        }
        if !map.get("kind").is_some_and(Value::is_string) {
            let manifest = bundled::row(crate::ID).map(|row| &row.manifest);
            let kind = manifest.map(|m| m["contributes"]["canvasCheck"]["kind"]["id"].clone());
            map.insert("kind".into(), kind.unwrap_or_default());
        }
    }
    project
        .write(caps, "canvas.json", &format!("{}\n", js::pretty(&index)))
        .await
}

/// `system-init { project, mode, from?, force? }`: write `system/`. `create` writes a neutral starter,
/// `import` reads a Design Tokens file, `extract` a design system source with the adapter that recognises
/// it, and records where it came from. An existing `system/` is kept unless `force` is true.
pub async fn init(input: &Input, caps: &mut dyn BuiltinCaps) -> Result<Value, String> {
    let mode = match input.get("mode").and_then(Value::as_str) {
        Some(mode @ ("create" | "import" | "extract")) => mode,
        _ => return Err("mode is \"create\", \"import\" or \"extract\"".into()),
    };
    let force = match input.get("force") {
        None => false,
        Some(force) => force.as_bool().ok_or("force is true or false")?,
    };
    let from = match input.get("from") {
        None => None,
        Some(from) => Some(
            from.as_str()
                .filter(|from| !trim(from).is_empty())
                .ok_or("from is a path in the project's repository")?,
        ),
    };
    let access = access::project(caps, input.get("project")).await?;
    let project = access.project;
    let existing = !project.list(caps, "system").await?.is_empty();
    if existing && !force {
        return Err(
            "system/ already exists; pass force: true to overwrite the files this writes".into(),
        );
    }
    let mut notes: Vec<String> = Vec::new();
    let mut linked: Option<(String, String)> = None;
    let not_json = |e: serde_json::Error| format!("the tokens file is not valid JSON: {e}");
    let files = match mode {
        "create" => starter(),
        "import" => {
            let from = from.ok_or("import needs from: the Design Tokens file to read")?;
            let source = access.source.ok_or_else(|| {
                format!(
                    "{from} is not available: it must be a file inside the project's repository"
                )
            })?;
            let file = from.split('/').rfind(|part| !part.is_empty());
            let text = source.read(caps, file.unwrap_or_default()).await?;
            let text = text.ok_or_else(|| format!("{from} was not found"))?;
            let json: Value = serde_json::from_str(&text).map_err(not_json)?;
            // Component lengths (a system pacer wrote keeps them in `size`) go to both files.
            files_of(&parse(&json)?, &parse_sizes(&json)?, None)
        }
        _ => {
            let source = access.source.ok_or(
                "extract needs a source: pass from (a folder in the project's repository) or link one first",
            )?;
            let named = match from {
                Some(from) => from.to_owned(),
                None => {
                    let index = project.read(caps, "canvas.json").await?;
                    let index = index.as_deref().unwrap_or("{}");
                    let index: Value = serde_json::from_str(index).map_err(not_json)?;
                    let named = index["system"]["source"].as_str();
                    named.ok_or("extract needs a source: pass from")?.to_owned()
                }
            };
            let adapter = detect(&source, caps).await?.ok_or_else(|| {
                format!("no adapter recognises {named}: it needs a tokens.json in pacer's schema, or css files with custom properties on :root")
            })?;
            let read = adapter.read(&source, caps).await?;
            if !read.skipped.is_empty() {
                notes.push(format!(
                    "left out of the system, because tokens.json cannot hold the name or value: {}",
                    read.skipped.join(", ")
                ));
            }
            let mut files = files_of(&read.tokens, &read.sizes, read.rules);
            if let Some(css) = read.components_css {
                files.push(("components/components.css", css));
            }
            let folder = source_folder(&named, access.source_root.as_deref())?;
            linked = Some((folder, adapter.hash(&source, caps).await?));
            files
        }
    };
    let mut written = Vec::new();
    for (path, text) in &files {
        let path = format!("system/{path}");
        project.write(caps, &path, text).await?;
        written.push(path);
    }
    record_source(&project, caps, linked.as_ref()).await?;
    if existing {
        notes.push("force overwrote the files this tool writes; it cannot delete, so files of the earlier system that this one does not write (such as components/*.html) are still there".into());
    }
    let mut result = json!({"mode": mode, "written": written});
    if let Some((source, hash)) = linked {
        result["source"] = json!(source);
        result["sourceHash"] = json!(hash);
    }
    result["notes"] = json!(notes);
    Ok(result)
}
