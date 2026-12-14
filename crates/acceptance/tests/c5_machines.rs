#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox};
use serde_json::Value;
#[test]
fn machine_cli_and_discovery_use_only_sandbox_identity_and_no_radio() {
    let sb = Sandbox::new(Opts::core_off());
    let show = sb.cli(&["machine", "show", "--json"]);
    assert_eq!(show.code, 0, "{show:?}");
    let first: Value = serde_json::from_str(&show.stdout).unwrap();
    let renamed = sb.cli(&["machine", "rename", "C5", "fixture", "--json"]);
    assert_eq!(renamed.code, 0, "{renamed:?}");
    let renamed: Value = serde_json::from_str(&renamed.stdout).unwrap();
    assert_eq!(renamed["id"], first["id"]);
    assert_eq!(renamed["name"], "C5 fixture");
    assert_eq!(sb.cli(&["machine", "rotate"]).code, 2);
    let rotated = sb.cli(&["machine", "rotate", "--yes", "--json"]);
    assert_eq!(rotated.code, 0, "{rotated:?}");
    let rotated: Value = serde_json::from_str(&rotated.stdout).unwrap();
    assert_eq!(rotated["oldId"], first["id"]);
    assert_ne!(rotated["newId"], first["id"]);
    let list = sb.cli(&["discovery", "ls", "--json"]);
    assert_eq!(list.code, 0, "{list:?}");
    let list: Value = serde_json::from_str(&list.stdout).unwrap();
    assert_eq!(list["available"], false);
    let off = sb.cli(&["discovery", "off"]);
    assert_eq!(off.code, 0, "{off:?}");
    assert_eq!(off.stdout, "Discovery is off.\n");
    let network = sb.cli(&["discovery", "network"]);
    assert_eq!(network.code, 0, "{network:?}");
    let missing = sb.cli(&["discovery", "pair", "abcdef"]);
    assert_eq!(missing.code, 2, "{missing:?}");
    assert!(missing.stderr.contains("not found"));
    let question = sb.cli(&["question", "list", "--json"]);
    // S6.W8 supplies the native question store after the C5 command port.
    assert_eq!(question.code, 0, "{question:?}");
    assert_eq!(
        serde_json::from_str::<Value>(&question.stdout).unwrap(),
        serde_json::json!([])
    );
    assert!(question.stderr.is_empty(), "{question:?}");
}
#[test]
fn dropped_stub_ssh_is_a_failed_host_check_with_exit_one() {
    let strategy = "planner: codex\naccounts:\n  codex: {kind: codex}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\nhosts:\n  box: {ssh: c5.invalid}\n";
    let sb = Sandbox::new(Opts {
        strategy_yaml: Some(strategy.into()),
        ..Opts::core_off()
    });
    let _cleanup = HostCleanup(sb.pacer_home());
    sb.stub_script(
        "ssh",
        "#!/bin/sh\nprintf 'stub connection dropped\\n' >&2\nexit 255\n",
    );
    let list = sb.cli(&["host", "list", "--json"]);
    assert_eq!(list.code, 0, "{list:?}");
    let checked = sb.cli(&["host", "check", "box", "--json"]);
    assert_eq!(checked.code, 1, "{checked:?}");
    let value: Value = serde_json::from_str(&checked.stdout).unwrap();
    assert_eq!(value["ok"], false);
    assert!(
        value["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["ok"] == false)
    );
}

#[test]
fn question_with_the_core_on_forwards_its_original_arguments() {
    let mut sb = Sandbox::new(Opts::core_on());
    sb.stub_script("question-core", "#!/bin/sh\nprintf '%s\\n' \"$@\"\n");
    sb.set_env(
        "PACER_CORE_ARGV",
        &serde_json::json!([sb.stubs_dir().join("question-core")]).to_string(),
    );
    let output = sb.cli(&["question", "get", "question-1", "--json"]);
    assert_eq!(output.code, 0, "{output:?}");
    assert_eq!(output.stdout, "question\nget\nquestion-1\n--json\n");
}

#[test]
fn setup_without_a_tty_requires_confirmation_and_never_mutates_the_stub_host() {
    let strategy = "planner: codex\naccounts:\n  codex: {kind: codex}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\nhosts:\n  box:\n    ssh: c5.invalid\n    repos:\n      github.com/acme/app: '~/app'\n";
    let sb = Sandbox::new(Opts {
        strategy_yaml: Some(strategy.into()),
        ..Opts::core_off()
    });
    let _cleanup = HostCleanup(sb.pacer_home());
    let repo = sb.repo();
    for args in [
        vec![
            "remote",
            "set-url",
            "origin",
            "https://github.com/acme/app.git",
        ],
        vec!["config", "--local", "user.name", "C5 Fixture"],
        vec!["config", "--local", "user.email", "fixture@example.invalid"],
    ] {
        let mut git = vec!["-C", repo.to_str().unwrap()];
        git.extend(args);
        assert_eq!(sb.run_on_path("git", &git).code, 0);
    }
    sb.stub_script("ssh",r#"#!/bin/sh
IFS= read -r input
for last; do :; done
encoded=$(printf '%s' "$last" | sed 's/.*printf %s \([A-Za-z0-9+/=]*\) |.*/\1/')
program=$(printf '%s' "$encoded" | base64 -d)
printf '__PACER_BEGIN__\n'
case "$program" in
 *'glibc='*) printf 'os=Linux\narch=x86_64\nglibc=2.35\ngit=git version 2.43.0\nsetsid=/usr/bin/setsid\nscript=script from util-linux 2.39\ntail=/usr/bin/tail\ncodex=/usr/bin/codex\n';;
 *'exists=1'*) printf 'exists=1\ngit=1\norigin=https://github.com/acme/app.git\nname=C5 Fixture\nemail=fixture@example.invalid\n';;
 *) printf '%s' "$program" > "$(dirname "$0")/unexpected-mutation";exit 97;;
esac
nonce=$(printf '%s' "$program" | sed -n 's/.*__PACER_DONE__=\([a-f0-9-]*\).*/\1/p')
[ -z "$nonce" ] || printf '\n__PACER_DONE__=%s\n' "$nonce"
"#);
    let setup = sb.cli(&[
        "host",
        "setup",
        "box",
        "--repo",
        sb.repo().to_str().unwrap(),
    ]);
    assert!([0, 1].contains(&setup.code), "{setup:?}");
    assert!(setup.stdout.contains("Set repo-local identity on box to C5 Fixture <fixture@example.invalid>? [y/N] (confirmation required)"),"{setup:?}");
    assert!(
        !sb.stubs_dir().join("unexpected-mutation").exists(),
        "{setup:?}"
    );
}

struct HostCleanup(std::path::PathBuf);
impl Drop for HostCleanup {
    fn drop(&mut self) {
        use sha2::{Digest, Sha256};
        use std::os::unix::fs::MetadataExt;
        let path = self.0.join("ssh").join(format!("cm-{}", "f".repeat(40)));
        if path.as_os_str().len() >= 104
            && let Ok(meta) = std::fs::metadata(&self.0)
        {
            let hash = hex::encode(Sha256::digest(self.0.as_os_str().as_encoded_bytes()));
            let _ =
                std::fs::remove_dir_all(format!("/tmp/pacer-ssh-{}-{}", meta.uid(), &hash[..16]));
        }
    }
}
