//! `ensureManagedClaudeStatusLine` (`src/install/claude-managed-telemetry.ts`): account-scoped
//! passive quota capture, added to a new pacer-managed Claude home without replacing a status
//! line the user already has. Every failure leaves the home untouched; `account.add` ignores it.
use crate::{
    account_list_ops::shq,
    js::{resolve, stringify},
};
use pacer_foundation::Ctx;
use serde_json::{Map, Value, json};
use std::{
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

/// A binary path that will still exist after a checkout or temp directory is gone.
fn stable(value: &str) -> bool {
    if value.is_empty() || !Path::new(value).is_absolute() {
        return false;
    }
    let resolved = resolve(Path::new(value)).to_string_lossy().into_owned();
    const TRANSIENT: [&str; 5] = [
        "/.work/",
        "/worktrees/",
        "/.worktrees/",
        "/private/tmp/",
        "/var/folders/",
    ];
    !TRANSIENT.iter().any(|part| resolved.contains(part))
}

fn on_path(ctx: &Ctx, name: &str) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    let path = ctx.env.get("PATH")?;
    path.split(':').filter(|d| !d.is_empty()).find_map(|dir| {
        let candidate = Path::new(dir).join(name);
        let meta = std::fs::metadata(&candidate).ok()?;
        (meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            .then(|| candidate.to_string_lossy().into_owned())
    })
}

/// `parseJsonc` for an object: comments and trailing commas are dropped, then strict JSON.
fn parse_jsonc_object(text: &str) -> Option<Map<String, Value>> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    // Skips white space and comments from `i`; `None` is an unterminated comment.
    let skip = |mut i: usize| -> Option<usize> {
        while i < chars.len() {
            match chars[i] {
                ' ' | '\t' | '\r' | '\n' => i += 1,
                '/' if chars.get(i + 1) == Some(&'/') => {
                    while i < chars.len() && chars[i] != '\n' {
                        i += 1;
                    }
                }
                '/' if chars.get(i + 1) == Some(&'*') => {
                    let mut j = i + 2;
                    while j + 1 < chars.len() && !(chars[j] == '*' && chars[j + 1] == '/') {
                        j += 1;
                    }
                    if j + 1 >= chars.len() {
                        return None;
                    }
                    i = j + 2;
                }
                _ => break,
            }
        }
        Some(i)
    };
    while i < chars.len() {
        let c = chars[i];
        if c == '"' {
            out.push(c);
            i += 1;
            while i < chars.len() {
                let d = chars[i];
                out.push(d);
                i += 1;
                if d == '\\' {
                    if let Some(next) = chars.get(i) {
                        out.push(*next);
                        i += 1;
                    }
                } else if d == '"' {
                    break;
                }
            }
        } else if c == '/' && matches!(chars.get(i + 1), Some('/' | '*')) {
            i = skip(i)?;
            out.push(' ');
        } else if c == ',' {
            let next = skip(i + 1)?;
            if !matches!(chars.get(next), Some('}' | ']')) {
                out.push(',');
            }
            i += 1;
        } else {
            out.push(c);
            i += 1;
        }
    }
    match serde_json::from_str::<Value>(&out).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// Whether the status line was added.
pub(crate) fn ensure_managed_claude_status_line(ctx: &Ctx, account: &Value) -> bool {
    if account["kind"] != "claude" || account["source"] != "pacer" {
        return false;
    }
    let Some(folder) = account["home"]
        .as_str()
        .filter(|h| !h.is_empty())
        .map(|h| crate::js::expand_home(h, &ctx.home))
    else {
        return false;
    };
    let binary = ctx
        .env
        .get("PACER_BIN")
        .cloned()
        .into_iter()
        .chain(on_path(ctx, "pacer"))
        .find(|b| stable(b));
    let Some(binary) = binary else { return false };
    if !folder.exists() {
        return false;
    }
    let path = folder.join("settings.json");
    let mut settings = Map::new();
    if path.exists() {
        if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
            return false;
        }
        match std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| parse_jsonc_object(&text))
        {
            Some(parsed) => settings = parsed,
            None => return false,
        }
    }
    if settings.contains_key("statusLine") {
        return false;
    }
    settings.insert(
        "statusLine".into(),
        json!({"type": "command", "command": format!("{} statusline", shq(&binary))}),
    );
    let text = format!("{}\n", stringify(&Value::Object(settings), 2));
    write_atomic(&path, text.as_bytes()).is_ok()
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let nonce: u128 = rand::random();
    let temp = PathBuf::from(format!("{}.{nonce:032x}.tmp", path.display()));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&temp, path)
    })();
    let _ = std::fs::remove_file(&temp);
    result
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn account(home: &Path) -> Value {
        json!({"kind": "claude", "source": "pacer", "home": home.display().to_string()})
    }

    fn ctx(root: &Path) -> Ctx {
        let env = [("PACER_BIN".to_owned(), "/opt/pacer/bin/pacer".to_owned())].into();
        Ctx::with(root.join("home"), root.join("pacer"), env, 1.0)
    }

    #[test]
    fn an_existing_status_line_or_unreadable_settings_are_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        for settings in [
            "{\"statusLine\": {\"type\": \"mine\"}}",
            "// c\n{\"statusLine\": null}",
            "{not json",
            "[1]",
        ] {
            let home = dir.path().join("h");
            std::fs::create_dir_all(&home).unwrap();
            std::fs::write(home.join("settings.json"), settings).unwrap();
            assert!(
                !ensure_managed_claude_status_line(&ctx, &account(&home)),
                "{settings}"
            );
            assert_eq!(
                std::fs::read_to_string(home.join("settings.json")).unwrap(),
                settings
            );
            std::fs::remove_dir_all(&home).unwrap();
        }
    }

    #[test]
    fn user_settings_survive_and_only_pacer_homes_are_wired() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        let home = dir.path().join("h");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("settings.json"),
            "{\"theme\": \"dark\", /* keep */ \"n\": [1,]}",
        )
        .unwrap();
        assert!(ensure_managed_claude_status_line(&ctx, &account(&home)));
        let saved: Value =
            serde_json::from_str(&std::fs::read_to_string(home.join("settings.json")).unwrap())
                .unwrap();
        assert_eq!(saved["theme"], "dark");
        assert_eq!(saved["n"], json!([1]));
        assert_eq!(
            saved["statusLine"]["command"],
            "/opt/pacer/bin/pacer statusline"
        );
        let other = json!({"kind": "codex", "source": "pacer", "home": home.display().to_string()});
        assert!(!ensure_managed_claude_status_line(&ctx, &other));
        let orca = json!({"kind": "claude", "source": "orca", "home": home.display().to_string()});
        assert!(!ensure_managed_claude_status_line(&ctx, &orca));
    }

    #[test]
    fn jsonc_drops_comments_and_trailing_commas() {
        let parsed =
            parse_jsonc_object("{\n // c\n \"a\": [1, 2,], /* x */ \"b\": \"//no\",\n}").unwrap();
        assert_eq!(parsed["a"], json!([1, 2]));
        assert_eq!(parsed["b"], "//no");
        assert!(parse_jsonc_object("[1]").is_none());
        assert!(parse_jsonc_object("{\"a\": 1 /* open").is_none());
        assert!(parse_jsonc_object("{\"a\": }").is_none());
    }

    #[test]
    fn unstable_binaries_are_not_wired() {
        assert!(!stable("relative/pacer"));
        assert!(!stable("/var/folders/x/pacer"));
        assert!(!stable("/srv/dev/repo/.work/pacer"));
        assert!(stable("/usr/local/bin/pacer"));
    }
}
