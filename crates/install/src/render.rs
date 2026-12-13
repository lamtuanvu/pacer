//! Rendering and reading of the service registration files: a launchd plist and a systemd
//! user unit. The renderers quote every value so that arguments with markup, `%`, `$`, quotes
//! or newlines survive; the readers recover exactly what the renderers wrote.
use std::{collections::BTreeMap, fmt};

/// The marker both files carry; uninstall refuses a file without it.
pub const MARKER: &str = "Managed by pacer service";

/// What a registration says: who the job is and what it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceDef {
    pub label: String,
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub log: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum RenderError {
    /// A NUL or a control character that XML or a unit file cannot carry.
    Unrepresentable(String),
    /// The text is not a registration this module wrote.
    Unreadable(&'static str),
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unrepresentable(what) => write!(f, "cannot register {what}"),
            Self::Unreadable(what) => write!(f, "unreadable registration: {what}"),
        }
    }
}

impl std::error::Error for RenderError {}

fn check(def: &ServiceDef) -> Result<(), RenderError> {
    if def.argv.is_empty() || def.argv[0].is_empty() {
        return Err(RenderError::Unrepresentable("an empty command".into()));
    }
    let bad = |s: &str| {
        s.chars()
            .any(|c| c == '\0' || (c.is_control() && !"\n\r\t".contains(c)))
    };
    let all = def
        .argv
        .iter()
        .chain(def.env.keys())
        .chain(def.env.values())
        .chain([&def.label, &def.log]);
    for value in all {
        if bad(value) {
            return Err(RenderError::Unrepresentable(
                "a value with a control character".into(),
            ));
        }
    }
    if def.label.is_empty() || def.label.chars().any(char::is_control) {
        return Err(RenderError::Unrepresentable("a label".into()));
    }
    if def
        .env
        .keys()
        .any(|k| k.is_empty() || k.contains(['=', '\n', ' ']))
    {
        return Err(RenderError::Unrepresentable("an environment name".into()));
    }
    Ok(())
}

fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\r' => out.push_str("&#13;"),
            c => out.push(c),
        }
    }
    out
}

fn xml_unescape(text: &str) -> String {
    text.replace("&#13;", "\r")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// The launchd plist: `RunAtLoad`, `KeepAlive`, `ProcessType=Standard` (a `Background` job is
/// throttled) and `AbandonProcessGroup` (a restart must not kill running agents or the update
/// child).
pub fn render_plist(def: &ServiceDef) -> Result<String, RenderError> {
    check(def)?;
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
    );
    out.push_str(&format!(
        "<!-- {MARKER} -->\n<plist version=\"1.0\">\n<dict>\n"
    ));
    out.push_str(&format!(
        "  <key>Label</key><string>{}</string>\n",
        xml_escape(&def.label)
    ));
    out.push_str("  <key>ProgramArguments</key>\n  <array>\n");
    for arg in &def.argv {
        out.push_str(&format!("    <string>{}</string>\n", xml_escape(arg)));
    }
    out.push_str("  </array>\n  <key>EnvironmentVariables</key>\n  <dict>\n");
    for (key, value) in &def.env {
        out.push_str(&format!(
            "    <key>{}</key><string>{}</string>\n",
            xml_escape(key),
            xml_escape(value)
        ));
    }
    out.push_str("  </dict>\n");
    out.push_str("  <key>RunAtLoad</key><true/>\n  <key>KeepAlive</key><true/>\n");
    out.push_str("  <key>ProcessType</key><string>Standard</string>\n");
    out.push_str("  <key>AbandonProcessGroup</key><true/>\n");
    for key in ["StandardOutPath", "StandardErrorPath"] {
        out.push_str(&format!(
            "  <key>{key}</key><string>{}</string>\n",
            xml_escape(&def.log)
        ));
    }
    out.push_str("</dict>\n</plist>\n");
    Ok(out)
}

fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = text.find(open)? + open.len();
    let end = text[start..].find(close)? + start;
    Some(&text[start..end])
}

fn strings(block: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = block;
    while let Some(start) = rest.find("<string>") {
        let from = start + "<string>".len();
        let Some(end) = rest[from..].find("</string>") else {
            break;
        };
        out.push(xml_unescape(&rest[from..from + end]));
        rest = &rest[from + end + "</string>".len()..];
    }
    out
}

/// Read back a plist written by [`render_plist`].
pub fn parse_plist(text: &str) -> Result<ServiceDef, RenderError> {
    if !text.contains(MARKER) {
        return Err(RenderError::Unreadable("no pacer marker"));
    }
    let label = between(text, "<key>Label</key><string>", "</string>")
        .map(xml_unescape)
        .ok_or(RenderError::Unreadable("no Label"))?;
    let argv = strings(
        between(text, "<key>ProgramArguments</key>", "</array>")
            .ok_or(RenderError::Unreadable("no ProgramArguments"))?,
    );
    let env_block = between(text, "<key>EnvironmentVariables</key>", "</dict>")
        .ok_or(RenderError::Unreadable("no EnvironmentVariables"))?;
    let mut env = BTreeMap::new();
    let mut rest = env_block;
    while let Some(start) = rest.find("<key>") {
        let from = start + "<key>".len();
        let Some(key_end) = rest[from..].find("</key>") else {
            break;
        };
        let key = xml_unescape(&rest[from..from + key_end]);
        let after = &rest[from + key_end + "</key>".len()..];
        let value = between(after, "<string>", "</string>")
            .map(xml_unescape)
            .ok_or(RenderError::Unreadable("environment value"))?;
        let skip = after.find("</string>").map_or(0, |i| i + "</string>".len());
        env.insert(key, value);
        rest = &after[skip..];
    }
    let log = between(text, "<key>StandardOutPath</key><string>", "</string>")
        .map(xml_unescape)
        .ok_or(RenderError::Unreadable("no StandardOutPath"))?;
    Ok(ServiceDef {
        label,
        argv,
        env,
        log,
    })
}

/// One systemd word in double quotes. `\` and `"` are escaped, newline and carriage return
/// become `\n` and `\r`. In `ExecStart`, `%` doubles (specifiers) and `$` doubles (variable
/// expansion); in `Environment`, only `%` doubles because `$` is literal there.
fn unit_word(text: &str, exec: bool) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '%' => out.push_str("%%"),
            '$' if exec => out.push_str("$$"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The systemd user unit: `Restart=always`, and `KillMode=process` so a restart does not kill
/// the cgroup's other processes (running agents, the update child).
pub fn render_unit(def: &ServiceDef) -> Result<String, RenderError> {
    check(def)?;
    if def.log.contains('\n') {
        return Err(RenderError::Unrepresentable(
            "a log path with a newline".into(),
        ));
    }
    let exec: Vec<String> = def.argv.iter().map(|a| unit_word(a, true)).collect();
    let mut out = format!(
        "# {MARKER}\n# label: {}\n[Unit]\nDescription=pacer service\n\n[Service]\nExecStart={}\n",
        def.label.replace('\n', " "),
        exec.join(" ")
    );
    for (key, value) in &def.env {
        out.push_str(&format!(
            "Environment={}\n",
            unit_word(&format!("{key}={value}"), false)
        ));
    }
    out.push_str("Restart=always\nKillMode=process\n");
    // systemd expands `%` specifiers (such as `%h`) in the log path.
    let spec_escaped = def.log.replace('%', "%%");
    out.push_str(&format!(
        "StandardOutput=append:{}\nStandardError=append:{}\n",
        spec_escaped, spec_escaped
    ));
    out.push_str("\n[Install]\nWantedBy=default.target\n");
    Ok(out)
}

/// Read one quoted word, returning the value and the rest of the text.
fn read_word(text: &str, exec: bool) -> Option<(String, &str)> {
    let mut chars = text.strip_prefix('"')?.char_indices();
    let body = &text[1..];
    let mut out = String::new();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some((out, &body[i + 1..])),
            '\\' => match chars.next()?.1 {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                other => out.push(other),
            },
            '%' => {
                let (_, next) = chars.next()?;
                if next != '%' {
                    return None;
                }
                out.push('%');
            }
            '$' if exec => {
                let (_, next) = chars.next()?;
                if next != '$' {
                    return None;
                }
                out.push('$');
            }
            c => out.push(c),
        }
    }
    None
}

/// Read back a unit written by [`render_unit`].
pub fn parse_unit(text: &str) -> Result<ServiceDef, RenderError> {
    parse_unit_with(text, None)
}

/// Read a unit pacer wrote, or one TypeScript wrote (no label line, a quoted `StandardOutput`):
/// `label` names the service when the file does not. For finding an owner and for putting an
/// old registration back by re-rendering it, never for deciding what may be loaded.
pub fn parse_unit_lenient(text: &str, label: &str) -> Result<ServiceDef, RenderError> {
    parse_unit_with(text, Some(label))
}

fn parse_unit_with(text: &str, fallback: Option<&str>) -> Result<ServiceDef, RenderError> {
    if !text.contains(MARKER) {
        return Err(RenderError::Unreadable("no pacer marker"));
    }
    let label = text
        .lines()
        .find_map(|l| l.strip_prefix("# label: "))
        .or(fallback)
        .ok_or(RenderError::Unreadable("no label"))?
        .to_owned();
    let mut argv = Vec::new();
    let mut env = BTreeMap::new();
    let mut log = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("ExecStart=") {
            let mut rest = rest;
            while !rest.is_empty() {
                let (word, tail) =
                    read_word(rest, true).ok_or(RenderError::Unreadable("ExecStart"))?;
                argv.push(word);
                rest = tail.strip_prefix(' ').unwrap_or(tail);
            }
        } else if let Some(rest) = line.strip_prefix("Environment=") {
            let (word, _) = read_word(rest, false).ok_or(RenderError::Unreadable("Environment"))?;
            let (key, value) = word
                .split_once('=')
                .ok_or(RenderError::Unreadable("Environment"))?;
            env.insert(key.to_owned(), value.to_owned());
        } else if let Some(rest) = line.strip_prefix("StandardOutput=append:") {
            log = Some(rest.replace("%%", "%"));
        } else if fallback.is_some()
            && let Some(rest) = line.strip_prefix("StandardOutput=\"")
            && let Some((word, _)) = read_word(&format!("\"{rest}"), false)
            && let Some(path) = word.strip_prefix("append:")
        {
            log = Some(path.to_owned());
        }
    }
    Ok(ServiceDef {
        label,
        argv,
        env,
        log: log.ok_or(RenderError::Unreadable("no StandardOutput"))?,
    })
}

/// The program a registration file runs, read leniently: it also reads a file TypeScript wrote
/// (no label line in a unit, other keys in a plist). `None` when there is none to find.
pub fn binary_in_file(text: &str, plist: bool) -> Option<String> {
    if plist {
        let block = between(text, "<key>ProgramArguments</key>", "</array>")?;
        return strings(block).into_iter().next();
    }
    let rest = text
        .lines()
        .find_map(|line| line.strip_prefix("ExecStart="))?;
    match read_word(rest, true) {
        Some((word, _)) => Some(word),
        None => rest.split_whitespace().next().map(str::to_owned),
    }
}

#[cfg(test)]
mod tests;
