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
        ("fx-climb", "a/../../run.sh"),
        ("fx-peer", "./../fx-up/run.sh"),
        ("fx-dots", "a/../..x/run.sh"),
        ("fx-self", "./"),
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
        "a/",
        ".",
        "a/..",
        "./../x",
        "a/./../../x",
        "..x/a",
        "a/../..x",
        "./a/",
        "a\\b",
        "a\0b",
    ] {
        assert!(guard::clean_relative(bad).is_err(), "{bad:?}");
    }
    for (entry, clean) in [
        ("bin/run", "bin/run"),
        ("./a", "a"),
        ("././a", "a"),
        ("a/../run.sh", "run.sh"),
        ("bin//./run", "bin/run"),
        ("a//b/..", "a"),
        ("a/b/../../run.sh", "run.sh"),
    ] {
        assert_eq!(
            guard::clean_relative(entry).unwrap(),
            std::path::Path::new(clean),
            "{entry:?}"
        );
    }
}

/// `./run.sh` and `a/../run.sh` load, as in TypeScript, and name the file `run.sh` names. The
/// checks on that file are the same: a link out of the folder is refused however it is spelled.
#[test]
fn a_dotted_entry_loads_and_keeps_the_file_checks() {
    let fx = Fx::new();
    for (id, entry) in [
        ("fx-dot", "./run.sh"),
        ("fx-inner", "a/../run.sh"),
        ("fx-deep", "bin/./../run.sh"),
    ] {
        let mut m = manifest(id);
        m["entry"] = json!(entry);
        let dir = fx.install_with(id, m);
        let loaded = discover::load(&dir, id).unwrap_or_else(|e| panic!("{entry}: {e}"));
        assert_eq!(loaded.entry, dir.canonicalize().unwrap().join("run.sh"));
        fs::remove_file(dir.join("run.sh")).unwrap();
        let outside = fx.tmp.path().join("outside.sh");
        fs::write(&outside, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o755)).unwrap();
        symlink(&outside, dir.join("run.sh")).unwrap();
        assert!(refusal(&fx, id).contains("symbolic link"), "{entry}");
    }
    // A linked folder on the way is refused too.
    let mut m = manifest("fx-via");
    m["entry"] = json!("./bin/run.sh");
    let dir = fx.install_with("fx-via", m);
    let away = fx.tmp.path().join("away");
    fs::create_dir(&away).unwrap();
    fs::copy(dir.join("run.sh"), away.join("run.sh")).unwrap();
    symlink(&away, dir.join("bin")).unwrap();
    assert!(
        refusal(&fx, "fx-via").contains("symbolic link"),
        "{}",
        refusal(&fx, "fx-via")
    );
}

/// Every id in the bundled table names no plugin folder: neither discovery path reads it.
#[test]
fn a_bundled_id_is_never_a_folder_plugin() {
    let fx = Fx::new();
    let rows = pacer_plugin_ops::bundled::rows();
    assert!(!rows.is_empty());
    for row in rows {
        fx.install(&row.id);
        assert!(
            discover::find(&fx.ctx.pacer_home, &row.id).is_none(),
            "{}",
            row.id
        );
    }
    let found = discover::scan(&fx.ctx.pacer_home).unwrap();
    assert_eq!(found.len(), rows.len());
    for folder in found {
        assert_eq!(
            folder.outcome.unwrap_err(),
            format!("installed folder shadows the bundled plugin {}", folder.id)
        );
    }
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
fn only_the_points_typescript_refuses_are_refused_at_load() {
    let fx = Fx::new();
    let refused = [
        (
            "assistant",
            "only bundled plugins may serve the assistant extension point until installed plugins are sandboxed",
        ),
        (
            "hostRunner",
            "only the bundled pacer-ssh and pacer-remote-caller plugins may serve the hostRunner and remoteCaller extension points",
        ),
        (
            "remoteCaller",
            "only the bundled pacer-ssh and pacer-remote-caller plugins may serve the hostRunner and remoteCaller extension points",
        ),
    ];
    for (point, text) in refused {
        let mut m = manifest("fx-point");
        m["contributes"] = json!({ point: {} });
        if point == "hostRunner" {
            m["contributes"] = json!({ point: {"kinds": ["ssh"]} });
        }
        fx.install_with("fx-point", m);
        assert_eq!(refusal(&fx, "fx-point"), text, "{point}");
    }
    for (point, value) in [
        ("executor", json!({"backends": ["direct"]})),
        ("agentSession", json!({})),
        ("endpoint", json!({})),
        ("diagnostic", json!({})),
        ("planner", json!({})),
    ] {
        let mut m = manifest("fx-point");
        m["contributes"] = json!({ point: value });
        fx.install_with("fx-point", m);
        assert!(
            discover::load(&fx.root().join("fx-point"), "fx-point").is_ok(),
            "{point} loads"
        );
    }
}

#[test]
fn capability_names_the_schema_does_not_know_are_refused_with_its_text() {
    let fx = Fx::new();
    let known = [
        "worktree",
        "hosts",
        "orca",
        "assistant.tool",
        "identity.sign",
        "entitlement.report",
    ];
    for cap in known {
        let mut m = manifest("fx-cap");
        m["host"] = json!("^1.13");
        m["capabilities"] = json!([{"name": cap, "scopes": ["fx-sign"]}]);
        fx.install_with("fx-cap", m);
        assert!(
            discover::load(&fx.root().join("fx-cap"), "fx-cap").is_ok(),
            "{cap} loads"
        );
    }
    for cap in ["run", "remote", "duplex", "bundle"] {
        let mut m = manifest("fx-cap");
        m["capabilities"] = json!([{"name": cap}]);
        fx.install_with("fx-cap", m);
        let text = refusal(&fx, "fx-cap");
        assert!(
            text.starts_with(
                "capabilities.0.name: Invalid option: expected one of \"tasks.read\"|"
            ),
            "{text}"
        );
    }
}

#[test]
fn the_checks_run_in_the_order_typescript_runs_them() {
    let fx = Fx::new();
    let entry = "entry must be a relative path inside the plugin folder";
    let mut m = manifest("fx-other");
    m["contributes"] = json!({"assistant": {}});
    fx.install_with("fx-order", m);
    assert_eq!(
        refusal(&fx, "fx-order"),
        "manifest id fx-other does not match folder fx-order"
    );
    for bad in ["/bin/sh", "../x.sh", ".."] {
        let mut m = manifest("fx-order");
        m["entry"] = json!(bad);
        m["contributes"] = json!({"assistant": {}});
        fx.install_with("fx-order", m);
        assert_eq!(refusal(&fx, "fx-order"), entry, "{bad}");
    }
    let mut m = manifest("fx-order");
    m["host"] = json!(">=99.0.0");
    m["contributes"] = json!({"assistant": {}, "hostRunner": {"kinds": ["ssh"]}});
    fx.install_with("fx-order", m);
    assert!(refusal(&fx, "fx-order").starts_with("only bundled plugins may serve the assistant"));
    let mut m = manifest("fx-order");
    m["host"] = json!(">=99.0.0");
    fx.install_with("fx-order", m);
    assert_eq!(
        refusal(&fx, "fx-order"),
        "needs host >=99.0.0; this pacer serves 1.13.0"
    );
}

#[test]
fn an_incompatible_host_range_or_malformed_manifest_is_refused() {
    let fx = Fx::new();
    let mut m = manifest("fx-host");
    m["host"] = json!(">=99.0.0");
    fx.install_with("fx-host", m);
    assert!(
        refusal(&fx, "fx-host").starts_with("needs host >=99.0.0"),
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
    m["contributes"] = json!({"assistant": {}});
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

/// A folder whose name is no plugin id is a refused row, as in TypeScript; one the listing must not
/// print (a control character) and a dot folder are left out.
#[test]
fn a_folder_with_an_odd_name_is_listed_as_refused() {
    let fx = Fx::new();
    for name in [
        "fx plain name",
        "fx-caf\u{e9}",
        "fx-\u{1b}[31m",
        "fx\nname",
        ".staging",
    ] {
        fx.install_with(name, support::manifest("fx-other"));
    }
    let found = pacer_plugin_registry::discover::scan(&fx.ctx.pacer_home).unwrap();
    let rows: Vec<(&str, &str)> = found
        .iter()
        .map(|f| (f.id.as_str(), f.outcome.as_ref().unwrap_err().as_str()))
        .collect();
    assert_eq!(
        rows,
        [
            (
                "fx plain name",
                "manifest id fx-other does not match folder fx plain name"
            ),
            (
                "fx-caf\u{e9}",
                "manifest id fx-other does not match folder fx-caf\u{e9}"
            ),
        ]
    );
    assert!(pacer_plugin_registry::discover::find(&fx.ctx.pacer_home, "fx plain name").is_none());
}
