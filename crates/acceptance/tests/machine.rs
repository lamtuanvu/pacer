//! S5.1 scenarios M1-M7: the machine identity, answered natively with the core off.
//! Every scenario runs with `PACER_CORE=off`; none may `allow_core_reach`.
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn off() -> Sandbox {
    Sandbox::new(Opts::core_off())
}

fn ok(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .permissions()
        .mode()
        & 0o777
}

fn audit(sb: &Sandbox) -> Vec<Value> {
    fs::read_to_string(sb.pacer_home().join("logs/identity-audit.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{l}: {e}")))
        .collect()
}

/// M1: two reads show one name and key; the key file is 0600 and the salt lives outside the home.
#[test]
fn m1_two_reads_show_the_same_identity_and_the_key_file_is_private() {
    let sb = off();
    let service = sb.serve();
    let a = ok(&sb, &service, "machine.get", json!({}));
    let b = ok(&sb, &service, "machine.get", json!({}));
    assert_eq!(a, b);
    assert_eq!(a["id"].as_str().map(str::len), Some(52), "{a}");
    assert_eq!(a["cloneSuspected"], false);
    let key = sb.pacer_home().join("identity/machine.key");
    assert_eq!(mode(&key), 0o600);
    assert_eq!(mode(&sb.pacer_home().join("identity/machine.json")), 0o600);
    let salts = sb.home().join(".local/state/pacer/install-salt");
    let entries: Vec<_> = fs::read_dir(&salts)
        .unwrap_or_else(|e| panic!("{e}"))
        .collect();
    assert_eq!(entries.len(), 1, "one salt per home");
}

/// M2: rotation changes the key and id, appends an audit line, and the old key is replaced.
#[test]
fn m2_rotate_changes_the_key_and_appends_an_audit_line() {
    let sb = off();
    let service = sb.serve();
    let before = ok(&sb, &service, "machine.get", json!({}));
    let key = sb.pacer_home().join("identity/machine.key");
    let old_key = fs::read(&key).unwrap_or_default();
    let rotated = ok(&sb, &service, "machine.rotate", json!({}));
    assert_eq!(rotated["oldId"], before["id"]);
    let after = ok(&sb, &service, "machine.get", json!({}));
    assert_eq!(after["id"], rotated["newId"]);
    assert_ne!(after["id"], before["id"]);
    assert_eq!(after["rotatedFrom"], before["id"]);
    assert!(after["rotationSignature"].is_string(), "{after}");
    assert_ne!(fs::read(&key).unwrap_or_default(), old_key);
    assert_eq!(mode(&key), 0o600);
    assert!(
        !sb.pacer_home()
            .join("identity/machine.key.staging")
            .exists()
    );
    let lines = audit(&sb);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["purpose"], "rotate");
    assert_eq!(lines[0]["machineId"], before["id"]);
    assert_eq!(
        mode(&sb.pacer_home().join("logs/identity-audit.jsonl")),
        0o600
    );
}

/// M3: a process killed between staging and the swap: the next start completes the rotation.
#[cfg(feature = "test-seams")]
#[test]
fn m3_a_rotation_killed_after_staging_completes_on_the_next_start() {
    let mut sb = off();
    let before = {
        let service = sb.serve();
        ok(&sb, &service, "machine.get", json!({}))
    };
    // The failpoint is read when the process starts: restart the service with it set.
    sb.set_env("PACER_TEST_FAILPOINT", "identity.rotate.staged");
    let doomed = sb.serve();
    // The service exits mid-request, so the harness client sees no HTTP reply at all.
    let died = std::thread::scope(|scope| {
        scope
            .spawn(|| sb.http(&doomed, "machine.rotate", json!({})))
            .join()
            .is_err()
    });
    assert!(died, "the service should have died inside machine.rotate");
    let staging = sb.pacer_home().join("identity/machine.key.staging");
    assert!(staging.exists(), "the staged key is on disk");
    let meta =
        fs::read_to_string(sb.pacer_home().join("identity/machine.json")).unwrap_or_default();
    assert!(meta.contains("pendingRotation"), "{meta}");
    drop(doomed);
    sb.unset_env("PACER_TEST_FAILPOINT");
    // A killed process leaves its identity lock behind; locks go stale after 120 s (see the report).
    let lock = sb.pacer_home().join("orca/identity.lock");
    assert!(lock.exists(), "the killed process left its lock");
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(150);
    fs::File::options()
        .write(true)
        .open(&lock)
        .and_then(|f| f.set_modified(old))
        .unwrap_or_else(|e| panic!("{e}"));
    let next = sb.serve();
    let after = ok(&sb, &next, "machine.get", json!({}));
    assert_ne!(after["id"], before["id"], "the rotation completed");
    assert_eq!(after["rotatedFrom"], before["id"]);
    assert!(!staging.exists());
    let meta =
        fs::read_to_string(sb.pacer_home().join("identity/machine.json")).unwrap_or_default();
    assert!(!meta.contains("pendingRotation"), "{meta}");
}

/// M4: a home copied to another path is flagged; its salt is not copied along.
#[test]
fn m4_a_copied_home_is_flagged_as_copied() {
    let mut sb = off();
    {
        let service = sb.serve();
        let first = ok(&sb, &service, "machine.get", json!({}));
        assert_eq!(first["cloneSuspected"], false);
    }
    let copy = sb.scratch("copied-home").join("pacer-home");
    let status = Command::new("/bin/cp")
        .arg("-R")
        .arg(sb.pacer_home())
        .arg(&copy)
        .status()
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(status.success());
    sb.set_env("PACER_HOME", &copy.to_string_lossy());
    let service = sb.serve();
    let seen = ok(&sb, &service, "machine.get", json!({}));
    assert_eq!(seen["cloneSuspected"], true, "{seen}");
    // Rotating gives the copy its own identity and clears the flag.
    ok(&sb, &service, "machine.rotate", json!({}));
    let fresh = ok(&sb, &service, "machine.get", json!({}));
    assert_eq!(fresh["cloneSuspected"], false, "{fresh}");
    // The copy gets its own identity with no succession statement from the copied key.
    assert_ne!(fresh["id"], seen["id"]);
    assert!(fresh.get("rotatedFrom").is_none(), "{fresh}");
    assert!(fresh.get("rotationSignature").is_none(), "{fresh}");
}

/// M5: control and bidi characters are stripped and the name is cut to 64.
#[test]
fn m5_names_are_stripped_and_cut_to_64_characters() {
    let sb = off();
    let service = sb.serve();
    let got = ok(&sb, &service, "machine.get", json!({}));
    let name = format!("a\u{202e}b\u{0007}c\u{200b}{}", "x".repeat(100));
    let set = ok(
        &sb,
        &service,
        "machine.set",
        json!({"name": name, "expect_rev": got["rev"]}),
    );
    let stored = set["name"].as_str().unwrap_or_default();
    assert_eq!(stored.chars().count(), 64, "{stored}");
    assert!(stored.starts_with("abcx"), "{stored}");
    assert!(!stored.chars().any(|c| c.is_control() || c == '\u{202e}'));
    let again = ok(&sb, &service, "machine.get", json!({}));
    assert_eq!(again["name"], set["name"]);
    let stale = sb.http(
        &service,
        "machine.set",
        json!({"name": "other", "expect_rev": got["rev"]}),
    );
    assert_eq!(stale.status, 409, "{}", stale.body);
}

/// M6: two rotations at once with the audit log at its limit: one generation moved, no line lost.
#[test]
fn m6_concurrent_rotations_move_one_audit_generation_and_lose_no_line() {
    let sb = off();
    let service = sb.serve();
    ok(&sb, &service, "machine.get", json!({}));
    let logs = sb.pacer_home().join("logs");
    fs::create_dir_all(&logs).unwrap_or_else(|e| panic!("{e}"));
    let seed =
        "{\"at\":1,\"pluginId\":\"seed\",\"purpose\":\"seed-line\",\"outcome\":\"signed\"}\n";
    let count = 1024 * 1024 / seed.len() + 1;
    fs::write(logs.join("identity-audit.jsonl"), seed.repeat(count))
        .unwrap_or_else(|e| panic!("{e}"));
    std::thread::scope(|scope| {
        let both: Vec<_> = (0..2)
            .map(|_| scope.spawn(|| sb.http(&service, "machine.rotate", json!({}))))
            .collect();
        for h in both {
            let reply = h
                .join()
                .unwrap_or_else(|_| panic!("rotate thread panicked"));
            assert_eq!(reply.status, 200, "{}", reply.body);
        }
    });
    let moved = fs::read_to_string(logs.join("identity-audit.jsonl.1")).unwrap_or_default();
    assert_eq!(moved.lines().count(), count);
    assert!(moved.lines().all(|l| l.contains("seed-line")));
    let current = audit(&sb);
    assert_eq!(current.len(), 2, "{current:?}");
    assert!(current.iter().all(|l| l["purpose"] == "rotate"));
}

/// M7: with a Keychain (a `security` stub on PATH), no secret value appears in any argv.
#[cfg(target_os = "macos")]
#[test]
fn m7_no_secret_value_appears_in_the_argv_of_security() {
    let sb = off();
    let items = sb.scratch("keychain-items");
    let log = items.join("argv.log");
    // A faithful enough `security`: items are files named by account; values arrive on stdin.
    sb.stub_script(
        "security",
        &format!(
            r#"#!/usr/bin/perl
use strict;
my $dir = '{dir}';
open(my $log, '>>', "$dir/argv.log"); print $log join(' ', map {{ "[$_]" }} @ARGV), "\n"; close $log;
sub arg {{ my $f = shift; for my $i (0..$#ARGV) {{ return $ARGV[$i+1] if $ARGV[$i] eq $f }} return '' }}
sub file {{ my $a = shift; $a =~ s{{/}}{{_}}g; return "$dir/item-$a" }}
if ($ARGV[0] eq '-i') {{
  my $line = <STDIN>; my @w = split ' ', $line; my ($a, $x) = ('', '');
  for my $i (0..$#w) {{ $a = $w[$i+1] if $w[$i] eq '-a'; $x = $w[$i+1] if $w[$i] eq '-X' }}
  open(my $o, '>', file($a)); print $o $x; close $o; exit 0;
}}
if ($ARGV[0] eq 'find-generic-password') {{
  my $f = file(arg('-a')); exit 44 unless -f $f;
  open(my $i, '<', $f); my $x = <$i>; close $i; my $b = pack('H*', $x);
  print(($b =~ /^[\x20-\x7e]*$/ ? $b : $x), "\n"); exit 0;
}}
if ($ARGV[0] eq 'delete-generic-password') {{ my $f = file(arg('-a')); exit 44 unless -f $f; unlink $f; exit 0 }}
exit 1;
"#,
            dir = items.display()
        ),
    );
    let keychains = sb.home().join("Library/Keychains");
    fs::create_dir_all(&keychains).unwrap_or_else(|e| panic!("{e}"));
    fs::write(keychains.join("login.keychain-db"), "").unwrap_or_else(|e| panic!("{e}"));
    let service = sb.serve();
    let first = ok(&sb, &service, "machine.get", json!({}));
    ok(&sb, &service, "machine.rotate", json!({}));
    let after = ok(&sb, &service, "machine.get", json!({}));
    assert_ne!(first["id"], after["id"]);
    assert!(
        !sb.pacer_home().join("identity/machine.key").exists(),
        "the key is in the keychain"
    );
    let argv = fs::read_to_string(&log).unwrap_or_default();
    assert!(argv.contains("[-i]"), "{argv}");
    let mut checked = 0;
    for entry in fs::read_dir(&items)
        .unwrap_or_else(|e| panic!("{e}"))
        .flatten()
    {
        if entry.file_name().to_string_lossy().starts_with("item-") {
            let value = fs::read_to_string(entry.path()).unwrap_or_default();
            assert!(value.trim().len() >= 64);
            assert!(!argv.contains(value.trim()), "a secret value is in argv");
            checked += 1;
        }
    }
    assert!(checked >= 2, "key and salt items exist");
}
