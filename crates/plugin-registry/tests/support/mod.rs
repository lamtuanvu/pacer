//! Fixture plugins: small `/bin/sh` programs in a temporary `PACER_HOME`. They speak
//! just enough of the line protocol (`plugin.hello`, `$/cancel`, a few `fx.*` methods).
//! Nothing here touches a real plugin, home or install.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use pacer_foundation::Ctx;
use pacer_plugin_ops::config::edit_config;
use pacer_plugin_registry::{Host, HostConfig};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
};

pub const SCRIPT: &str = r#"#!/bin/sh
mode=$(cat mode 2>/dev/null)
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
env > env.txt
[ "$mode" = deaf ] && trap '' TERM
while IFS= read -r line; do
  case "$line" in *'"method":"$/cancel"'*) echo cancel >> cancel.txt; continue;; esac
  id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
  case "$line" in
    *'"method":"plugin.hello"'*)
      printf '%s\n' "$line" > hello.txt
      [ "$mode" = hang ] && continue
      pid=$PACER_PLUGIN_ID; proto=$PACER_PLUGIN_PROTOCOL
      [ "$mode" = wrongid ] && pid=somebody-else
      [ "$mode" = major ] && proto=2.0.0
      [ "$mode" = die-in-hello ] && exit 4
      reply "$id" "{\"id\":\"$pid\",\"version\":\"1.0.0\",\"protocol\":\"$proto\",\"contributes\":[]}";;
    *'"method":"diagnostic.ping"'*) reply "$id" '{}';;
    *'"method":"fx.echo"'*) reply "$id" '{"ok":true}';;
    *'"method":"fx.die"'*) exit 3;;
    *'"method":"fx.slow"'*) :;;
    *'"method":"fx.cap"'*)
      printf '{"jsonrpc":"2.0","id":900,"method":"capability.fs.read","params":{"path":"/etc/passwd"}}\n'
      IFS= read -r answer; echo "$answer" > cap.txt; reply "$id" '{"ok":true}';;
    *'"method":"fx.stderr"'*)
      reply "$id" '{"ok":true}'
      yes 'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx' | head -c 5000000 >&2;;
    *) reply "$id" '{}';;
  esac
done
"#;

pub fn manifest(id: &str) -> Value {
    json!({
        "id": id, "version": "1.0.0", "publisher": "fixture",
        "host": ">=1.13.0", "tier": "free", "reentrant": false,
        "entry": "run.sh",
        "capabilities": [{"name": "log"}],
        "contributes": {"mcpTools": []}
    })
}

pub struct Fx {
    pub tmp: tempfile::TempDir,
    pub ctx: Ctx,
}

impl Fx {
    pub fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let pacer_home = home.join("pacer-home");
        fs::create_dir_all(&pacer_home).unwrap();
        fs::set_permissions(&pacer_home, fs::Permissions::from_mode(0o700)).unwrap();
        let env = HashMap::from([("PATH".to_owned(), "/usr/bin:/bin".to_owned())]);
        let ctx = Ctx::with(home, pacer_home, env, 0.0);
        fs::write(ctx.pacer_home.join("strategy.yaml"), "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\n").unwrap();
        Self { tmp, ctx }
    }

    pub fn root(&self) -> PathBuf {
        self.ctx.pacer_home.join("plugins")
    }

    pub fn dir(&self, id: &str) -> PathBuf {
        self.root().join(id)
    }

    /// An installed fixture plugin with the standard script and manifest.
    pub fn install(&self, id: &str) -> PathBuf {
        self.install_with(id, manifest(id))
    }

    pub fn install_with(&self, id: &str, manifest: Value) -> PathBuf {
        let root = self.root();
        fs::create_dir_all(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        let dir = root.join(id);
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(dir.join("pacer-plugin.json"), manifest.to_string()).unwrap();
        fs::set_permissions(
            dir.join("pacer-plugin.json"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        let entry = dir.join("run.sh");
        fs::write(&entry, SCRIPT).unwrap();
        fs::set_permissions(&entry, fs::Permissions::from_mode(0o755)).unwrap();
        dir
    }

    pub fn set_mode(&self, id: &str, mode: &str) {
        fs::write(self.dir(id).join("mode"), mode).unwrap();
    }

    /// Grant `log` and enable.
    pub fn grant(&self, id: &str) {
        let grant =
            json!({"version": "1.0.0", "capabilities": ["log"], "mcpTools": [], "policy": false});
        edit_config(&self.ctx, id, Some(false), Some(Some(grant))).unwrap();
    }

    pub fn host(&self) -> Arc<Host> {
        Host::serving(self.cfg(None))
    }

    pub fn cfg(&self, gate: Option<PathBuf>) -> HostConfig {
        HostConfig::from_ctx(&self.ctx, gate, true)
    }

    /// The entries of the plugin folders, without the bundled rows the snapshot lists first.
    pub fn folders(&self, host: &Host) -> Vec<pacer_plugin_ops::public::Entry> {
        host.snapshot(&self.ctx)
            .unwrap()
            .into_iter()
            .filter(|e| !e.bundled)
            .collect()
    }

    pub fn state(&self, host: &Host, id: &str) -> String {
        host.snapshot(&self.ctx)
            .unwrap()
            .into_iter()
            .find(|e| e.id == id)
            .map(|e| e.state)
            .unwrap_or_default()
    }
}

pub fn path_in(dir: &Path, name: &str) -> PathBuf {
    dir.join(name)
}
