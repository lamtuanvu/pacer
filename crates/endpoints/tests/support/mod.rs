//! Shared fixtures: a temp home, a strategy with endpoint accounts, and a
//! recording `security` stub. No test here can reach the real Keychain: the
//! context's `PATH` holds only the stub's directory and the system tools.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

pub mod stub_http;

use pacer_foundation::Ctx;
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

pub const KEY: &str = "sk-live-0123456789abcdefSECRET";

pub struct Fixture {
    pub dir: tempfile::TempDir,
    pub ctx: Ctx,
}

pub fn strategy(accounts: &str) -> String {
    format!(
        "planner: claude-code\naccounts:\n  claude: {{kind: claude}}\n{accounts}runners:\n  claude-code: {{}}\n"
    )
}

pub const ENDPOINTS: &str = "  ep:\n    kind: endpoint\n    usage: unmetered\n    connection:\n      api: openai-compatible\n      base_url: https://example.test/v1\n      key: file\n      models: [{id: m1, name: Model One, context: 1000, output: 100, tools: true}]\n  kc:\n    kind: endpoint\n    usage: unmetered\n    connection:\n      api: openai-compatible\n      base_url: http://127.0.0.1:9/v1\n      key: keychain\n      models: [{id: m2, context: 2000, output: 200, tools: false}]\n  open:\n    kind: endpoint\n    usage: unmetered\n    connection:\n      api: openai-compatible\n      base_url: http://127.0.0.1:8/v1\n      key: none\n      models: [{id: m3, context: 3000, output: 300, tools: true}]\n";

impl Fixture {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let mut env = HashMap::new();
        env.insert("PATH".into(), format!("{}:/usr/bin:/bin", bin.display()));
        env.insert("HOME".into(), home.display().to_string());
        let ctx = Ctx::with(home, dir.path().join("pacer"), env, 1_000.0);
        Self { dir, ctx }
    }

    pub fn root(&self) -> &Path {
        self.dir.path()
    }

    pub fn write_strategy(&self, accounts: &str) {
        std::fs::create_dir_all(&self.ctx.pacer_home).unwrap();
        std::fs::write(
            self.ctx.pacer_home.join("strategy.yaml"),
            strategy(accounts),
        )
        .unwrap();
    }

    /// Install the recording `security` stub (items are files under the temp root).
    pub fn security_stub(&self) {
        let root = self.root();
        std::fs::create_dir_all(root.join("items")).unwrap();
        let script = STUB.replace("__ROOT__", &root.display().to_string());
        let path = root.join("bin").join("security");
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Every argv the stub saw, one line per call, plus `stdin` verbs for `-i`.
    pub fn argv_log(&self) -> String {
        std::fs::read_to_string(self.root().join("argv.log")).unwrap_or_default()
    }

    /// The `-i` stdin lines. These carry the hex of the test key: stdin only.
    pub fn stdin_log(&self) -> String {
        std::fs::read_to_string(self.root().join("stdin.log")).unwrap_or_default()
    }

    pub fn all_files(&self, under: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![under.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    out.push(path);
                }
            }
        }
        out
    }
}

pub fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

const STUB: &str = r#"#!/bin/sh
ROOT="__ROOT__"
one() {
  cmd="$1"; shift; svc=""; acct=""; hex=""; w=0
  while [ $# -gt 0 ]; do
    case "$1" in
      -s) svc="$2"; shift 2;;
      -a) acct="$2"; shift 2;;
      -X) hex="$2"; shift 2;;
      -w) w=1; shift;;
      *) shift;;
    esac
  done
  f="$ROOT/items/$svc.$(printf %s "$acct" | tr / _)"
  case "$cmd" in
    add-generic-password) [ -f "$ROOT/fail-add" ] && return 0; printf %s "$hex" > "$f"; return 0;;
    find-generic-password)
      [ -f "$f" ] || return 44
      if [ "$w" = 1 ]; then xxd -r -p "$f"; echo; fi
      return 0;;
    delete-generic-password) [ -f "$f" ] || return 44; rm -f "$f"; return 0;;
  esac
  return 1
}
if [ "$1" = "-i" ]; then
  echo "-i" >> "$ROOT/argv.log"
  while read -r line; do
    echo "$line" >> "$ROOT/stdin.log"
    one $line
  done
  exit 0
fi
echo "$*" >> "$ROOT/argv.log"
one "$@"
exit $?
"#;
