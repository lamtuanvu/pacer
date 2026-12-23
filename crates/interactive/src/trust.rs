//! Claude Code asks about folder trust before it loads pacer's hooks, so an unattended run would
//! wait unseen. `src/exec/claude-trust.ts`: the folder pacer created for the task is marked
//! trusted in the account's config, the way Claude's own dialog marks it, and the external import
//! prompt of its repository is answered "No". Only the named `projects` entries are touched; the
//! rest of the file is written back as it was and never logged, copied or returned.
use pacer_exec::login_env::Env;
use serde_json::{Map, Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    sync::Mutex,
    time::Duration,
};
use unicode_normalization::UnicodeNormalization;

/// proper-lockfile's retry schedule, as Claude's own writers use it.
const LOCK_WAITS: [u64; 4] = [50, 100, 200, 250];
const ABSENT: &str = "the Claude config file does not exist yet";
/// Grants of one service run one at a time.
static GRANTS: Mutex<()> = Mutex::new(());

/// The person's answers to Claude's project MCP prompt; server names only.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Choices {
    pub enabled: Vec<String>,
    pub disabled: Vec<String>,
}

/// The file Claude Code reads its account state from in this environment.
pub fn config_file(env: &Env, home: &Path) -> PathBuf {
    let dir = env
        .get("CLAUDE_CONFIG_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from);
    let legacy = dir
        .clone()
        .unwrap_or_else(|| home.join(".claude"))
        .join(".config.json");
    if legacy.exists() {
        return legacy;
    }
    let custom = env
        .get("CLAUDE_CODE_CUSTOM_OAUTH_URL")
        .is_some_and(|v| !v.is_empty());
    dir.unwrap_or_else(|| home.to_owned()).join(if custom {
        ".claude-custom-oauth.json"
    } else {
        ".claude.json"
    })
}

fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// The lexical and the real path: Claude may use either as the key.
fn folder_keys(dir: &Path) -> Vec<String> {
    let nfc = |path: &Path| path.to_string_lossy().nfc().collect::<String>();
    let mut keys = vec![nfc(&lexical(dir))];
    if let Ok(real) = fs::canonicalize(dir) {
        let real = nfc(&real);
        if !keys.contains(&real) {
            keys.push(real);
        }
    }
    keys
}

/// The config and the real file behind it, which is what the lock and the rename use.
fn read_config(file: &Path) -> Result<(PathBuf, Map<String, Value>), &'static str> {
    let path = fs::canonicalize(file).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => ABSENT,
        _ => "the Claude config file is unreadable",
    })?;
    if !path.is_file() {
        return Err("the Claude config path is not a file");
    }
    let bytes = fs::read(&path).map_err(|_| "the Claude config file is unreadable")?;
    match serde_json::from_slice(&bytes) {
        Ok(Value::Object(config)) => Ok((path, config)),
        Ok(_) => Err("the Claude config file is not a JSON object"),
        Err(_) => Err("the Claude config file is not valid JSON"),
    }
}

/// The new config, or `None` when nothing has to change.
fn merge(
    config: &Map<String, Value>,
    trust: &[String],
    includes: &[String],
) -> Result<Option<Map<String, Value>>, &'static str> {
    let mut projects = match config.get("projects") {
        None => Map::new(),
        Some(Value::Object(projects)) => projects.clone(),
        Some(_) => return Err("the Claude config has a malformed projects entry"),
    };
    let on = |projects: &Map<String, Value>, keys: &[String], name: &str| {
        keys.iter()
            .any(|key| projects.get(key).is_some_and(|e| e[name] == true))
    };
    let trusted = on(&projects, trust, "hasTrustDialogAccepted");
    // An earlier answer to the import prompt, yes or no, is the person's and stays.
    let decided = includes.is_empty()
        || on(&projects, includes, "hasClaudeMdExternalIncludesApproved")
        || on(
            &projects,
            includes,
            "hasClaudeMdExternalIncludesWarningShown",
        );
    if trusted && decided {
        return Ok(None);
    }
    let mut set = |keys: &[String], name: &str| {
        for key in keys {
            let entry = projects.entry(key.clone()).or_insert_with(|| json!({}));
            if !entry.is_object() {
                *entry = json!({});
            }
            entry[name] = json!(true);
        }
    };
    if !trusted {
        set(trust, "hasTrustDialogAccepted");
    }
    if !decided {
        set(includes, "hasClaudeMdExternalIncludesWarningShown");
    }
    let mut next = config.clone();
    next.insert("projects".into(), Value::Object(projects));
    Ok(Some(next))
}

/// Claude's own `<file>.lock` directory lock; one that is held is never taken over.
struct Lock(PathBuf);

impl Lock {
    fn take(file: &Path) -> Option<Self> {
        let mut name = file.as_os_str().to_owned();
        name.push(".lock");
        let path = PathBuf::from(name);
        let mut waits = LOCK_WAITS.iter();
        loop {
            match fs::create_dir(&path) {
                Ok(()) => return Some(Self(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    std::thread::sleep(Duration::from_millis(*waits.next()?));
                }
                Err(_) => return None,
            }
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.0);
    }
}

const TEMPORARY: &str = ".pacer-trust-";

/// Temporary files a crash left behind hold a copy of the account state.
fn sweep(path: &Path) {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return;
    };
    let prefix = format!("{}{TEMPORARY}", name.to_string_lossy());
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let old = entry.metadata().is_ok_and(|m| {
            m.is_file()
                && m.modified()
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age > Duration::from_secs(60))
        });
        if name.starts_with(&prefix) && name.ends_with(".tmp") && old {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn replace(path: &Path, config: Map<String, Value>) -> std::io::Result<()> {
    let mode = fs::metadata(path)?.permissions().mode() & 0o777;
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(format!("{TEMPORARY}{}.tmp", uuid::Uuid::new_v4()));
    let temporary = PathBuf::from(temporary);
    let written = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&temporary)?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        let mut text = serde_json::to_vec_pretty(&Value::Object(config))?;
        text.push(b'\n');
        file.write_all(&text)?;
        file.sync_all()?;
        fs::rename(&temporary, path)
    })();
    let _ = fs::remove_file(&temporary);
    written
}

/// Marks `folder` trusted and, when the person has not answered for `project_root` yet, records a
/// declined external import for it. `Err` says why nothing was granted: Claude may then ask.
pub fn grant(file: &Path, folder: &Path, project_root: Option<&Path>) -> Result<(), &'static str> {
    let _one = GRANTS.lock().unwrap_or_else(|e| e.into_inner());
    let trust = folder_keys(folder);
    let includes = project_root.map(folder_keys).unwrap_or_default();
    let (path, config) = read_config(file)?;
    if merge(&config, &trust, &includes)?.is_none() {
        return Ok(());
    }
    sweep(&path);
    let _lock = Lock::take(&path).ok_or("the Claude config file is locked by another process")?;
    // Claude or another launcher may have written since the first read.
    let (current, config) = read_config(file)?;
    if current != path {
        return Err("the Claude config file moved during the update");
    }
    match merge(&config, &trust, &includes)? {
        None => Ok(()),
        Some(next) => {
            replace(&path, next).map_err(|_| "the Claude config file could not be updated")
        }
    }
}

/// `projectMcpChoices`: the answers given for the source checkouts, from their untracked
/// `.claude/settings.local.json` and the account's config. A server refused anywhere stays
/// refused, and a file that cannot be read may hold a refusal, so it is an error.
pub fn mcp_choices(file: &Path, roots: &[&Path]) -> Result<Choices, &'static str> {
    let mut enabled = std::collections::BTreeSet::new();
    let mut disabled = std::collections::BTreeSet::new();
    let mut take = |source: &Value| {
        for (key, set) in [
            ("enabledMcpjsonServers", &mut enabled),
            ("disabledMcpjsonServers", &mut disabled),
        ] {
            let names = source[key].as_array().into_iter().flatten();
            set.extend(
                names
                    .filter_map(Value::as_str)
                    .filter(|n| !n.is_empty())
                    .map(str::to_owned),
            );
        }
    };
    let mut keys: Vec<String> = Vec::new();
    for key in roots.iter().flat_map(|root| folder_keys(root)) {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    // Read where the folder is; the keys below are only how Claude names it.
    for root in roots {
        match fs::read(root.join(".claude/settings.local.json")) {
            Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                Ok(local) if local.is_object() => take(&local),
                _ => {
                    return Err(
                        "a source checkout's .claude/settings.local.json is not a valid JSON object",
                    );
                }
            },
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) => {}
            Err(_) => return Err("a source checkout's .claude/settings.local.json is unreadable"),
        }
    }
    match read_config(file) {
        Err(ABSENT) => {}
        Err(reason) => return Err(reason),
        Ok((_, config)) => match config.get("projects") {
            None => {}
            Some(Value::Object(projects)) => {
                keys.iter()
                    .filter_map(|key| projects.get(key))
                    .for_each(&mut take);
            }
            Some(_) => return Err("the Claude config has a malformed projects entry"),
        },
    }
    enabled.retain(|name| !disabled.contains(name));
    Ok(Choices {
        enabled: enabled.into_iter().collect(),
        disabled: disabled.into_iter().collect(),
    })
}

/// The folders of a source checkout the person may have answered Claude in (`gitInfo`): its top,
/// and the main checkout when it is a linked worktree.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Checkout {
    pub top: Option<PathBuf>,
    pub main: Option<PathBuf>,
    /// `main` when it is a real checkout, not the folder beside a bare repository.
    pub root: Option<PathBuf>,
}

impl Checkout {
    pub fn of(repo: &Path) -> Self {
        let repo = repo.to_string_lossy();
        let argv = [
            "git",
            "-C",
            &repo,
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-common-dir",
        ];
        let out = pacer_repos::run(&argv, None, Duration::from_secs(10));
        let mut lines = out.stdout.lines().map(PathBuf::from);
        let (Some(top), Some(common), 0) = (lines.next(), lines.next(), out.code) else {
            return Self::default();
        };
        let main = common.parent().map(Path::to_owned);
        Self {
            top: Some(top),
            root: main
                .clone()
                .filter(|_| common.file_name().is_some_and(|n| n == ".git")),
            main,
        }
    }
}

/// Claude would ask about folder trust and project MCP servers before anyone watches. Both are
/// answered only in `own`, a worktree pacer made for the task; anywhere else Claude asks. What was
/// not answered is added to `notes`.
pub fn answer_prompts(
    file: &Path,
    folder: &Path,
    own: bool,
    repo: &Path,
    source: &Checkout,
    notes: &mut String,
) -> Option<Choices> {
    const ONLY: &str = "only pacer-created task worktrees are";
    let granted = if own {
        grant(file, folder, source.root.as_deref())
    } else {
        Err(ONLY)
    };
    if let Err(why) = granted {
        notes.push_str(&format!("claude folder trust: not pre-approved ({why}); Claude may ask whether to trust this folder\n\n"));
    }
    let roots: Vec<&Path> = [Some(repo), source.top.as_deref(), source.main.as_deref()]
        .into_iter()
        .flatten()
        .collect();
    let answers = if own {
        mcp_choices(file, &roots)
    } else {
        Err(ONLY)
    };
    answers
        .inspect_err(|why| {
            notes.push_str(&format!("claude project MCP servers: not pre-approved ({why}); Claude may ask whether to use this project's MCP servers\n\n"));
        })
        .ok()
}

#[cfg(test)]
mod tests;
