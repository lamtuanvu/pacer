//! Manifest validation, id and path safety, SEC-7 modes (S2.11 scenario 3 refusals at load).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::result_large_err)]
mod support;
use pacer_plugin_registry::{discover, guard};
use serde_json::json;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
};
use support::{Fx, manifest};

fn refusal(fx: &Fx, id: &str) -> String {
    discover::load(&fx.dir(id), id).unwrap_err()
}

#[test]
fn a_valid_fixture_loads() {
    let fx = Fx::new();
    fx.install("fx-ok");
    let loaded = discover::load(&fx.dir("fx-ok"), "fx-ok").unwrap();
    assert!(loaded.entry.ends_with("fx-ok/run.sh"));
}

#[test]
fn ids_cannot_traverse() {
    for bad in [
        "..",
        ".",
        "a/b",
        "../x",
        "A1",
        "x",
        "-ab",
        "a b",
        "a.b",
        "",
        "ab\0",
        &"a".repeat(65),
    ] {
        assert!(!guard::valid_id(bad), "{bad:?}");
    }
    for good in ["ab", "fx-1", "a0"] {
        assert!(guard::valid_id(good));
    }
    let fx = Fx::new();
    fx.install("fx-ok");
    assert!(discover::find(&fx.ctx.pacer_home, "../fx-ok").is_none());
    assert!(discover::load(&fx.dir("fx-ok"), "../fx-ok").is_err());
}

#[test]
fn entry_paths_are_confined() {
    let fx = Fx::new();
    for (id, entry) in [
        ("fx-up", "../run.sh"),
        ("fx-abs", "/bin/sh"),
        ("fx-dot", "./run.sh"),
        ("fx-back", "a\\b"),
        ("fx-slash", "run.sh/"),
    ] {
        let mut m = manifest(id);
        m["entry"] = json!(entry);
        fx.install_with(id, m);
        assert!(
            refusal(&fx, id).contains("entry must be a relative path inside the plugin folder"),
            "{entry:?}: {}",
            refusal(&fx, id)
        );
    }
}

#[test]
fn clean_relative_refuses_every_escape_spelling() {
    for bad in [
        "",
        "..",
        "../x",
        "a/../../x",
        "/x",
        "a//b/..",
        "a/",
        "./a",
        "a\\b",
        "a\0b",
    ] {
        assert!(guard::clean_relative(bad).is_err(), "{bad:?}");
    }
    assert!(guard::clean_relative("bin/run").is_ok());
}

#[test]
fn a_symlinked_entry_or_folder_is_refused() {
    let fx = Fx::new();
    let dir = fx.install("fx-link");
    fs::remove_file(dir.join("run.sh")).unwrap();
    let outside = fx.tmp.path().join("outside.sh");
    fs::write(&outside, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o755)).unwrap();
    symlink(&outside, dir.join("run.sh")).unwrap();
    assert!(
        refusal(&fx, "fx-link").contains("symbolic link"),
        "{}",
        refusal(&fx, "fx-link")
    );
    // A folder that is a link to a real plugin folder.
    fx.install("fx-real");
    symlink(fx.dir("fx-real"), fx.root().join("fx-alias")).unwrap();
    assert!(
        discover::load(&fx.root().join("fx-alias"), "fx-alias")
            .unwrap_err()
            .contains("symbolic link")
    );
}

#[test]
fn writable_by_others_is_refused() {
    let fx = Fx::new();
    let dir = fx.install("fx-mode");
    fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o775)).unwrap();
    assert!(refusal(&fx, "fx-mode").contains("writable by group or others"));
    fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(refusal(&fx, "fx-mode").contains("writable by group or others"));
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(
        dir.join("pacer-plugin.json"),
        fs::Permissions::from_mode(0o666),
    )
    .unwrap();
    assert!(refusal(&fx, "fx-mode").contains("writable by group or others"));
    fs::set_permissions(
        dir.join("pacer-plugin.json"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o644)).unwrap();
    assert!(refusal(&fx, "fx-mode").contains("not executable"));
    // The plugins folder itself.
    fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(fx.root(), fs::Permissions::from_mode(0o777)).unwrap();
    assert!(
        discover::scan(&fx.ctx.pacer_home)
            .unwrap_err()
            .contains("unsafe")
    );
}

#[test]
fn manifest_id_must_match_the_folder() {
    let fx = Fx::new();
    let mut m = manifest("fx-other");
    m["entry"] = json!("run.sh");
    fx.install_with("fx-name", m);
    assert!(refusal(&fx, "fx-name").contains("does not match folder fx-name"));
}

#[test]
fn unsupported_points_and_capabilities_are_refused_at_load() {
    let fx = Fx::new();
    for point in [
        "executor",
        "hostRunner",
        "remoteCaller",
        "agentSession",
        "planner",
        "endpoint",
        "assistant",
        "diagnostic",
    ] {
        let mut m = manifest("fx-point");
        m["contributes"] = json!({ point: {} });
        fx.install_with("fx-point", m);
        assert_eq!(
            refusal(&fx, "fx-point"),
            format!("not supported in this build: {point}")
        );
    }
    for cap in [
        "worktree",
        "hosts",
        "orca",
        "run",
        "remote",
        "duplex",
        "bundle",
        "assistant.tool",
    ] {
        let mut m = manifest("fx-cap");
        m["capabilities"] = json!([{"name": cap}]);
        fx.install_with("fx-cap", m);
        assert_eq!(
            refusal(&fx, "fx-cap"),
            format!("not supported in this build: capability {cap}")
        );
    }
}

#[test]
fn an_incompatible_host_range_or_malformed_manifest_is_refused() {
    let fx = Fx::new();
    let mut m = manifest("fx-host");
    m["host"] = json!(">=99.0.0");
    fx.install_with("fx-host", m);
    assert!(
        refusal(&fx, "fx-host").contains("host range"),
        "{}",
        refusal(&fx, "fx-host")
    );
    let dir = fx.install("fx-bad");
    fs::write(dir.join("pacer-plugin.json"), "{not json").unwrap();
    assert!(refusal(&fx, "fx-bad").contains("invalid plugin manifest"));
    fs::write(dir.join("pacer-plugin.json"), vec![b' '; 300 * 1024]).unwrap();
    assert!(refusal(&fx, "fx-bad").contains("larger than"));
    let mut m = manifest("fx-bad");
    m["unexpectedTop"] = json!(1);
    m["capabilities"] = json!([{"name": "fs.read", "extra": true}]);
    fx.install_with("fx-bad", m);
    assert!(
        refusal(&fx, "fx-bad").contains("invalid plugin manifest"),
        "{}",
        refusal(&fx, "fx-bad")
    );
}

#[test]
fn scan_lists_good_and_refused_folders_and_skips_stray_files() {
    let fx = Fx::new();
    fx.install("fx-good");
    let mut m = manifest("fx-planner");
    m["contributes"] = json!({"planner": {}});
    fx.install_with("fx-planner", m);
    fs::write(fx.root().join("stray.txt"), "x").unwrap();
    fs::create_dir_all(fx.root().join(".hidden")).unwrap();
    let found = discover::scan(&fx.ctx.pacer_home).unwrap();
    let ids: Vec<_> = found
        .iter()
        .map(|f| (f.id.as_str(), f.outcome.is_ok()))
        .collect();
    assert_eq!(ids, [("fx-good", true), ("fx-planner", false)]);
}
