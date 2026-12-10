#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]
//! A stub `ssh` first on PATH, a temporary HOME and PACER_HOME. No real host, no `~/.ssh`.

use pacer_foundation::Ctx;
use pacer_ssh::SshHost;
use std::{collections::HashMap, fs, os::unix::fs::PermissionsExt, path::PathBuf};
use tempfile::TempDir;

/// The stub reads `mode` next to itself and records each call as `call-<pid>` (NUL-separated
/// argv) and `stdin-<pid>`. Modes:
/// - `probe`: chatter, marker, tool facts
/// - `255`: exit 255
/// - `nomarker`: output without the marker
/// - `done`: marker, `pid=7`, completion marker echoed from the remote command
/// - `nodone`: marker and output, exit 0, no completion marker
/// - `parse`: the remote command is read like a login shell does; each word goes to `parsed-<pid>`
/// - `bundle`: marker then the bytes of `bundle.file`
/// - `huge`: marker then 52 MB of zeros
/// - `stream-die`: marker, `hello`, then the stub kills itself
/// - `stream-early`: login chatter, then it kills itself before the marker
/// - `stream-ok`: marker, `hello`, echoes one stdin line, exits 0
/// - `hang`: sleeps 30 s
pub struct Stub {
    pub tmp: TempDir,
    pub bin: PathBuf,
    pub home: PathBuf,
    pub ctx: Ctx,
    pub host: SshHost,
}

const SCRIPT: &str = r#"#!/bin/sh
d=$(dirname "$0")
mode=$(cat "$d/mode")
f="$d/call-$$"
env > "$d/env-$$"
for a in "$@"; do printf '%s\0' "$a" >> "$f"; done
[ -f "$f" ] || : > "$f"
if [ "$1" = "-O" ]; then exit 0; fi
for last; do :; done
case "$mode" in
  probe)
    printf 'Welcome to the box\n__PACER_BEGIN__\nos=Linux\narch=x86_64\nglibc=2.35\ngit=git version 2.43.0\nsetsid=/usr/bin/setsid\ncodex=/usr/bin/codex\nsecret=hidden\nhome=/home/u\n' ;;
  255) echo "ssh: connect to host box port 22: Connection refused" >&2; exit 255 ;;
  nomarker) printf 'only login chatter\n' ;;
  done)
    nonce=${last##*__PACER_DONE__=}; nonce=${nonce%%\\n*}
    nonce=$(printf '%s' "$last" | sed -n 's/.*__PACER_DONE__=\([a-f0-9-]*\).*/\1/p')
    cat > "$d/stdin-$$"
    printf '__PACER_BEGIN__\n'
    if [ -f "$d/upload.path" ]; then cat "$d/upload.path"; else printf 'pid=7\n'; fi
    printf '\n__PACER_DONE__=%s\n' "$nonce" ;;
  nodone) printf '__PACER_BEGIN__\npid=7\n' ;;
  parse)
    cmd=${last#bash -lc }
    eval "set -- $cmd"
    for a in "$@"; do printf '%s\0' "$a" >> "$d/parsed-$$"; done
    printf '__PACER_BEGIN__\nexists=1\ngit=1\n' ;;
  bundle) printf '__PACER_BEGIN__\n'; cat "$d/bundle.file" ;;
  huge) printf '__PACER_BEGIN__\n'; head -c 52500000 /dev/zero ;;
  stream-die) printf '__PACER_BEGIN__\nhello'; kill -9 $$ ;;
  stream-early) printf 'chatter\n'; kill -9 $$ ;;
  stream-ok) printf '__PACER_BEGIN__\nhello\n'; read line; printf 'echo:%s\n' "$line" ;;
  hang) sleep 30 ;;
esac
"#;

impl Stub {
    pub fn new(mode: &str) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("bin");
        let home = tmp.path().join("home");
        let pacer_home = home.join(".pacer");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&pacer_home).unwrap();
        let ssh = bin.join("ssh");
        fs::write(&ssh, SCRIPT).unwrap();
        fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).unwrap();
        let mut env = HashMap::new();
        env.insert(
            "PATH".to_owned(),
            format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", bin.display()),
        );
        env.insert("HOME".to_owned(), home.display().to_string());
        // Must never reach a child.
        env.insert("PACER_TOKEN".to_owned(), "secret-token".to_owned());
        env.insert("PACER_HOME".to_owned(), "/should/not/pass".to_owned());
        env.insert("ANTHROPIC_API_KEY".to_owned(), "sk-secret".to_owned());
        let ctx = Ctx::with(home.clone(), pacer_home, env, 1_000.0);
        let host = SshHost::new(&ctx);
        let stub = Self {
            tmp,
            bin,
            home,
            ctx,
            host,
        };
        stub.mode(mode);
        stub
    }

    pub fn mode(&self, mode: &str) {
        fs::write(self.bin.join("mode"), mode).unwrap();
    }

    /// Every recorded call, each as its argument list.
    pub fn calls(&self) -> Vec<Vec<String>> {
        let mut names: Vec<_> = fs::read_dir(&self.bin)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("call-"))
            .map(|e| e.path())
            .collect();
        names.sort();
        names
            .into_iter()
            .map(|p| nul_split(&fs::read(p).unwrap()))
            .collect()
    }

    pub fn files(&self, prefix: &str) -> Vec<Vec<u8>> {
        let mut names: Vec<_> = fs::read_dir(&self.bin)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
            .map(|e| e.path())
            .collect();
        names.sort();
        names.into_iter().map(|p| fs::read(p).unwrap()).collect()
    }
}

impl Drop for Stub {
    fn drop(&mut self) {
        // A long temp path puts the control folder under /tmp; remove only ours.
        let (dir, short) = pacer_ssh::control::control_dir_path(&self.ctx.pacer_home, nix_uid());
        if short {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

fn nix_uid() -> u32 {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(".").map_or(0, |m| m.uid())
}

pub fn nul_split(bytes: &[u8]) -> Vec<String> {
    let mut parts: Vec<String> = bytes
        .split(|b| *b == 0)
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect();
    if parts.last().is_some_and(String::is_empty) {
        parts.pop();
    }
    parts
}
