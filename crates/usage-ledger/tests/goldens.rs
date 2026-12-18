//! Replays `test/fixtures/m3/status/usage-ledger.json`, recorded from the TypeScript ledger by
//! `test/native-usage-ledger-goldens.test.ts` (re-record with `UPDATE_M3_GOLDENS=1`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use pacer_foundation::Ctx;
use pacer_usage_ledger::{
    LedgerAgent, LedgerOwner, account_owners, claude_account_owner, claude_login_owner,
    claude_owner, claude_session_owner, claude_windows, codex_folder_owner, delete_ledger,
    ledger_owners_in_home, list_ledger_owners, prune_ledger, read_account_ledger, read_ledger,
    remove_legacy_usage_store, sweep_ledger_tmps, unlinked_ledger_owners, write_ledger,
};
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

const HOME: &str = "/home/golden";

fn cases(prefix: &str) -> Vec<Value> {
    let all: Vec<Value> = serde_json::from_str(include_str!(
        "../../../test/fixtures/m3/status/usage-ledger.json"
    ))
    .unwrap();
    all.into_iter()
        .filter(|c| c["name"].as_str().unwrap().starts_with(prefix))
        .collect()
}

/// The JSON text both ways, in key order: a number that JavaScript writes as `42` is `42` here.
fn same(actual: &Value, expected: &Value, name: &str) {
    assert_eq!(
        pacer_js_json::stringify(actual),
        pacer_js_json::stringify(expected),
        "{name}"
    );
}

fn ctx(pacer_home: &Path, home: &str, now: f64) -> Ctx {
    Ctx::with(
        PathBuf::from(home),
        pacer_home.to_path_buf(),
        HashMap::new(),
        now,
    )
}

fn write_files(root: &Path, files: &Value) {
    for (rel, text) in files.as_object().into_iter().flatten() {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text.as_str().unwrap()).unwrap();
    }
}

fn tree(root: &Path) -> Value {
    fn walk(root: &Path, dir: &Path, out: &mut Map<String, Value>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.insert(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                    Value::from(std::fs::read_to_string(&path).unwrap()),
                );
            }
        }
    }
    let mut out = Map::new();
    walk(root, root, &mut out);
    // As the recording lists them: by `localeCompare`.
    let mut entries: Vec<(String, Value)> = out.into_iter().collect();
    entries.sort_by(|a, b| pacer_js_json::js_semantics::locale_compare(&a.0, &b.0));
    Value::Object(entries.into_iter().collect())
}

fn agent(name: &str) -> LedgerAgent {
    LedgerAgent::ALL
        .into_iter()
        .find(|a| a.as_str() == name)
        .unwrap()
}

fn owner_of(value: &Value) -> LedgerOwner {
    LedgerOwner {
        kind: match value["kind"].as_str().unwrap() {
            "login" => "login",
            "folder" => "folder",
            _ => "account",
        },
        id: value["id"].as_str().unwrap().to_owned(),
    }
}

fn owner_value(owner: &LedgerOwner) -> Value {
    json!({"kind": owner.kind, "id": owner.id})
}

#[test]
fn ledger_writes_match_typescript() {
    for case in cases("ledger:") {
        let name = case["name"].as_str().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join(".pacer");
        write_files(&home, &case["input"]["files"]);
        let mut results = Vec::new();
        for step in case["input"]["steps"].as_array().unwrap() {
            let at = ctx(&home, HOME, step["now"].as_f64().unwrap());
            let owner = owner_of(&step["owner"]);
            let a = agent(step["agent"].as_str().unwrap());
            let result = write_ledger(
                &at,
                step["readOnly"] == true,
                a,
                &owner,
                &step["reading"],
                step["asked"] == true,
            );
            let stored = read_ledger(&at, a, &owner.id).map_or(Value::Null, |r| r.to_value());
            results.push(json!({"result": result.as_str(), "stored": stored}));
        }
        let actual = json!({"results": results, "files": tree(&home)});
        same(&actual, &case["expected"], name);
    }
}

#[test]
fn login_owners_match_typescript() {
    for case in cases("owner:") {
        let name = case["name"].as_str().unwrap();
        let dir = tempfile::tempdir().unwrap();
        write_files(dir.path(), &case["input"]["files"]);
        let at = ctx(
            &dir.path().join(".pacer"),
            dir.path().to_str().unwrap(),
            1.0,
        );
        let folder = case["input"]["folder"].as_str().unwrap();
        let folder = if folder.starts_with('~') {
            folder.to_owned()
        } else {
            dir.path().join(folder).to_string_lossy().into_owned()
        };
        let named = case["input"]["named"] == true;
        let login = claude_login_owner(&at, &folder, named);
        let owner = claude_owner(&at, &folder, named);
        let actual = json!({
            "login": login.as_ref().map_or(Value::Null, owner_value),
            "kind": owner.kind,
            "id": if owner.kind == "login" { json!(owner.id) } else { Value::Null },
        });
        same(&actual, &case["expected"], name);
    }
}

#[test]
fn owner_ids_match_typescript() {
    let case = &cases("owner-ids")[0];
    let at = ctx(Path::new("/nonexistent/.pacer"), HOME, 1.0);
    let with_env = |pairs: &[(&str, &str)]| {
        let mut c = at.clone();
        c.env = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        c
    };
    let named = json!({
        "folderOwnerHome": owner_value(&claude_owner(&at, "/home/golden/.claude", false)),
        "folderOwnerTilde": owner_value(&claude_owner(&at, "~/.claude", false)),
        "folderOwnerRelative": owner_value(&claude_owner(&at, "/home/golden/a/../b/./c/", true)),
        "codexLocal": owner_value(&codex_folder_owner(None, "/home/golden/.codex")),
        "codexHost": owner_value(&codex_folder_owner(Some("box"), "~/.codex")),
    });
    let hosts = &case["input"]["hosts"];
    let mut owners = Map::new();
    for (key, account) in case["input"]["accounts"].as_object().unwrap() {
        let h = if key.starts_with("codex") {
            hosts.clone()
        } else {
            json!({})
        };
        let list: Vec<Value> = account_owners(&at, account, &h)
            .iter()
            .map(|o| json!({"agent": o.agent.as_str(), "owner": owner_value(&o.owner), "host": o.host}))
            .collect();
        owners.insert(key.clone(), Value::Array(list));
    }
    let work = "/home/golden/profiles/work";
    let sessions = json!({
        "unset": owner_value(&claude_session_owner(&at)),
        "named": owner_value(&claude_session_owner(&with_env(&[("CLAUDE_CONFIG_DIR", work)]))),
        "token": owner_value(&claude_session_owner(&with_env(&[("CLAUDE_CODE_OAUTH_TOKEN", "t")]))),
        "tokenNamed": owner_value(&claude_session_owner(&with_env(&[("CLAUDE_CONFIG_DIR", work), ("ANTHROPIC_AUTH_TOKEN", "t")]))),
        "accountOwner": claude_account_owner(&at, &case["input"]["accounts"]["claudeHomeFolder"]).as_ref().map_or(Value::Null, owner_value),
    });
    let actual = json!({"named": named, "owners": owners, "sessions": sessions});
    same(&actual, &case["expected"], "owner-ids");
}

#[test]
fn account_readings_match_typescript() {
    for case in cases("read:") {
        let name = case["name"].as_str().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join(".pacer");
        let account = &case["input"]["account"];
        let hosts = &case["input"]["hosts"];
        for w in case["input"]["writes"].as_array().unwrap() {
            let at = ctx(&home, HOME, w["now"].as_f64().unwrap());
            let own = account_owners(&at, account, hosts)
                .into_iter()
                .find(|o| o.host.as_deref() == w["host"].as_str())
                .unwrap();
            let mut reading = json!({"capturedAt": w["now"], "windows": w["windows"],
                "source": w.get("source").cloned().unwrap_or(json!("session-log"))});
            if let Some(spend) = w.get("spendUsd") {
                reading["spendUsd"] = spend.clone();
            }
            write_ledger(&at, false, own.agent, &own.owner, &reading, false);
        }
        let at = ctx(&home, HOME, case["input"]["now"].as_f64().unwrap());
        same(
            &read_account_ledger(&at, account, hosts),
            &case["expected"],
            name,
        );
    }
}

#[test]
fn lifecycle_matches_typescript() {
    let all = cases("lifecycle:");
    let by = |name: &str| all.iter().find(|c| c["name"] == name).unwrap();
    const NOW: f64 = 1_800_000_000.0;
    const DAY: f64 = 86_400.0;

    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join(".pacer");
    let strategy = |accounts: &str| {
        format!(
            "planner: codex\naccounts:\n{accounts}\nrunners:\n  codex: {{}}\nrouting:\n  - default: [codex]\n"
        )
    };
    write_files(
        &home,
        &json!({
            "strategy.yaml": strategy("  codex: {kind: codex}\n  a: {kind: codex, home: /srv/codex-a}"),
            "strategies/spare.yaml": strategy("  codex: {kind: codex}\n  spare: {kind: codex, home: /srv/codex-spare}"),
            "strategies/broken.yaml": "{not a strategy",
        }),
    );
    let at = ctx(&home, HOME, NOW);
    let w = json!([{"name": "weekly", "usedPct": 10, "resetsAt": NOW + 3.0 * DAY, "lengthS": 604800, "paced": true}]);
    let put = |a: LedgerAgent, owner: &LedgerOwner, age: f64, source: &str| {
        let reading = json!({"capturedAt": NOW - age, "source": source, "windows": w});
        write_ledger(&at, false, a, owner, &reading, false);
    };
    let a = codex_folder_owner(None, "/srv/codex-a");
    let spare = codex_folder_owner(None, "/srv/codex-spare");
    let old = LedgerOwner {
        kind: "folder",
        id: "1".repeat(32),
    };
    let fresh = LedgerOwner {
        kind: "folder",
        id: "2".repeat(32),
    };
    put(LedgerAgent::Codex, &a, 30.0 * DAY, "session-log");
    put(LedgerAgent::Codex, &spare, 30.0 * DAY, "session-log");
    put(LedgerAgent::Codex, &old, 30.0 * DAY, "session-log");
    put(LedgerAgent::Codex, &fresh, 3.0 * DAY, "session-log");
    put(LedgerAgent::Claude, &fresh, 3.0 * DAY, "status-line");
    std::fs::write(
        home.join("usage/codex")
            .join(format!("{}.json", "3".repeat(32))),
        "{broken",
    )
    .unwrap();
    std::fs::write(home.join("usage/codex/not-an-owner.txt"), "x").unwrap();
    let mut keep: Vec<String> = ledger_owners_in_home(&at).into_iter().collect();
    keep.sort();
    let unlinked: Vec<Value> = unlinked_ledger_owners(&at, &ledger_owners_in_home(&at))
        .iter()
        .map(|(a, id)| json!({"agent": a.as_str(), "id": id}))
        .collect();
    let dry = prune_ledger(&at, true, &ledger_owners_in_home(&at));
    let removed = prune_ledger(&at, false, &ledger_owners_in_home(&at));
    let actual = json!({"keep": keep, "unlinked": unlinked, "dry": dry, "removed": removed,
        "owners": {"codex": list_ledger_owners(&at, LedgerAgent::Codex), "claude": list_ledger_owners(&at, LedgerAgent::Claude)}});
    same(
        &actual,
        &by("lifecycle:prune")["expected"],
        "lifecycle:prune",
    );

    let case = by("lifecycle:legacy");
    let legacy = tempfile::tempdir().unwrap();
    let legacy_home = legacy.path().join(".pacer");
    let mut files = Map::new();
    for name in case["input"]["files"].as_array().unwrap() {
        files.insert(format!("cache/{}", name.as_str().unwrap()), json!("{}"));
    }
    files.insert("state/usage/x.json".into(), json!("{}"));
    write_files(&legacy_home, &Value::Object(files));
    let at = ctx(&legacy_home, HOME, NOW);
    let names = |root: &Path| -> Vec<String> {
        let mut v: Vec<String> = tree(root).as_object().unwrap().keys().cloned().collect();
        v.sort();
        v
    };
    remove_legacy_usage_store(&at, true);
    let after_read_only = names(&legacy_home);
    remove_legacy_usage_store(&at, false);
    let mut expected_ro: Vec<String> = case["expected"]["afterReadOnly"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    expected_ro.sort();
    let mut expected_after: Vec<String> = case["expected"]["after"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    expected_after.sort();
    assert_eq!(after_read_only, expected_ro);
    assert_eq!(names(&legacy_home), expected_after);

    let case = by("lifecycle:tmp-sweep");
    let swept = tempfile::tempdir().unwrap();
    let sweep_home = swept.path().join(".pacer");
    let owner = "a".repeat(32);
    write_files(
        &sweep_home,
        &json!({
            format!("usage/claude/{owner}.json.1.u.tmp"): "{}",
            format!("usage/claude/{owner}.json"): "{}",
        }),
    );
    let at = ctx(&sweep_home, HOME, NOW);
    let now_ms = pacer_foundation::ctx::unix_now() * 1000.0;
    let young = sweep_ledger_tmps(&at, now_ms);
    let later = sweep_ledger_tmps(&at, now_ms + 2.0 * 3600.0 * 1000.0);
    assert_eq!(json!(young), case["expected"]["young"]);
    assert_eq!(json!(later), case["expected"]["later"]);
    let mut left: Vec<String> = tree(&sweep_home)
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    left.sort();
    assert_eq!(left, vec![format!("usage/claude/{owner}.json")]);
    delete_ledger(&at, false, LedgerAgent::Claude, &owner);
    assert!(list_ledger_owners(&at, LedgerAgent::Claude).is_empty());
}

#[test]
fn claude_windows_match_typescript() {
    for case in cases("claude-windows:") {
        let limits = case["input"].as_object().unwrap();
        let actual = Value::Array(claude_windows(limits));
        same(&actual, &case["expected"], case["name"].as_str().unwrap());
    }
}
