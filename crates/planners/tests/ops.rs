#![allow(clippy::expect_used, clippy::unwrap_used, clippy::result_large_err)]
//! S4.5: agent detection and its cache, the plugin skill chooser, the connect and disconnect
//! commands' library, and the refresh of recorded integrations. Everything runs in a temp HOME
//! with recording agent stubs first on PATH; no real agent CLI or service manager is reachable.
use pacer_foundation::ctx::Ctx;
use pacer_planners::{
    detect::detect_agents,
    manage::{
        Selection, install_planner, record_key, render_install, render_uninstall, uninstall_planner,
    },
    reconcile::reconcile_integrations,
    registry,
    skill_sources::{SkillEntry, SkillSource, skills_for},
};
use serde_json::{Value, json};
use std::{collections::HashMap, fs, os::unix::fs::PermissionsExt, path::Path};

struct World {
    _dir: tempfile::TempDir,
    home: std::path::PathBuf,
    pacer_home: std::path::PathBuf,
    bin: std::path::PathBuf,
}

fn script(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let pacer_home = dir.path().join("pacer");
    let bin = dir.path().join("bin");
    for d in [&home, &pacer_home, &bin] {
        fs::create_dir_all(d).unwrap();
    }
    World {
        _dir: dir,
        home,
        pacer_home,
        bin,
    }
}

impl World {
    fn log(&self) -> String {
        fs::read_to_string(self.home.join("calls.log")).unwrap_or_default()
    }

    /// A recording stub that answers `--version` with `version`.
    fn agent(&self, name: &str, version: &str) {
        script(
            &self.bin,
            name,
            &format!(
                "echo \"{name} $*\" >> \"$HOME/calls.log\"\n[ \"$1\" = \"--version\" ] && {{ echo '{version}'; exit 0; }}\nexit 1"
            ),
        );
    }

    fn ctx(&self, path: &str, argv: &str, now: f64) -> Ctx {
        let env = HashMap::from([
            ("PATH".to_string(), path.to_string()),
            ("PACER_BIN".to_string(), argv.to_string()),
            ("HOME".to_string(), self.home.to_string_lossy().into_owned()),
        ]);
        Ctx::with(self.home.clone(), self.pacer_home.clone(), env, now)
    }

    fn path(&self) -> String {
        self.bin.to_string_lossy().into_owned()
    }
}

fn row<'a>(rows: &'a [Value], agent: &str) -> &'a Value {
    rows.iter().find(|r| r["agent"] == agent).unwrap()
}

#[test]
fn a_second_detection_is_served_from_the_cache_and_a_changed_path_invalidates_it() {
    let w = world();
    w.agent("claude", "claude 1.2.3");
    w.agent("codex", "codex-cli 0.9.1");
    let ctx = w.ctx(&w.path(), "/opt/pacer/bin/pacer", 10_000.0);
    let first = detect_agents(&ctx, None);
    assert_eq!(row(&first, "claude-code")["version"], "1.2.3");
    assert_eq!(row(&first, "codex")["version"], "0.9.1");
    assert_eq!(row(&first, "opencode")["found"], false);
    assert_eq!(
        row(&first, "opencode")["install_hint"],
        "brew install opencode"
    );
    assert_eq!(
        w.log().lines().count(),
        2,
        "one version probe per found agent"
    );
    // The stub now says something else; the cache answers within the hour.
    w.agent("claude", "claude 9.9.9");
    let second = detect_agents(&w.ctx(&w.path(), "/x", 10_100.0), None);
    assert_eq!(second, first);
    assert_eq!(w.log().lines().count(), 2, "no probe ran");
    // A different PATH is a different cache key.
    let other = world();
    other.agent("codex", "codex-cli 2.0.0");
    let moved = detect_agents(&other.ctx(&other.path(), "/x", 10_100.0), None);
    assert_eq!(row(&moved, "claude-code")["found"], false);
    assert_eq!(row(&moved, "codex")["version"], "2.0.0");
    // After an hour the entry is stale.
    let later = detect_agents(&w.ctx(&w.path(), "/x", 13_700.0), None);
    assert_eq!(row(&later, "claude-code")["version"], "9.9.9");
    // A named host is never probed and never cached.
    let before = fs::read_dir(w.pacer_home.join("cache")).unwrap().count();
    let remote = detect_agents(&w.ctx(&w.path(), "/x", 13_700.0), Some("box"));
    assert!(remote.iter().all(|r| r["found"] == false));
    assert_eq!(
        fs::read_dir(w.pacer_home.join("cache")).unwrap().count(),
        before
    );
}

#[test]
fn the_cursor_and_grok_build_banners_set_the_identity_of_their_rows() {
    let w = world();
    w.agent("cursor-agent", "2026.01.02-abcdef1");
    w.agent("grok", "grok 1.2.3 (build x-1) [unified]");
    let rows = detect_agents(&w.ctx(&w.path(), "/x", 1.0), None);
    let cursor = row(&rows, "cursor");
    assert_eq!(cursor["found"], true);
    assert_eq!(cursor["version"], "2026.01.02-abcdef1");
    assert_eq!(
        cursor["path"],
        w.bin.join("cursor-agent").to_string_lossy().as_ref()
    );
    let grok = row(&rows, "grok");
    assert_eq!(grok["version"], "1.2.3");
    assert_eq!(grok["install_hint"], "Install the Grok Build CLI");
    // A banner that is neither product's gives no identity.
    w.agent("cursor-agent", "something else 1.0");
    fs::remove_file(w.bin.join("grok")).unwrap();
    let rows = detect_agents(&w.ctx(&w.path(), "/x", 99_999.0), None);
    assert!(rows.iter().all(|r| r["agent"] != "grok"));
    assert_eq!(row(&rows, "cursor")["version"], "1.0");
}

fn source(id: &str, bundled: bool, skills: &[&str], files: &[(&str, &str)]) -> SkillSource {
    SkillSource {
        id: id.into(),
        version: "1.0.0".into(),
        bundled,
        skills: skills
            .iter()
            .map(|n| SkillEntry {
                name: (*n).into(),
                description: "d".into(),
                file: format!("{n}.md"),
            })
            .collect(),
        files: files
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect(),
    }
}

#[test]
fn the_skill_chooser_orders_dedupes_holds_and_caps() {
    let w = world();
    let ctx = w.ctx("", "/x", 1.0);
    // Order is by plugin id then name; a bundled plugin's embedded files are the bodies.
    let found = skills_for(
        &ctx,
        &[
            source("zeta", true, &["one"], &[("one.md", "Z\n")]),
            source(
                "alpha",
                true,
                &["b", "a"],
                &[("a.md", "A\n"), ("b.md", "B\n")],
            ),
        ],
    );
    assert!(found.send);
    let names: Vec<_> = found
        .skills
        .iter()
        .map(|s| s.installed_name.as_str())
        .collect();
    assert_eq!(names, ["alpha-a", "alpha-b", "zeta-one"]);
    // Two plugins that give one installed name: the first by id keeps it, the other is said.
    let clash = skills_for(
        &ctx,
        &[
            source("foo", true, &["bar-baz"], &[("bar-baz.md", "x")]),
            source("foo-bar", true, &["baz"], &[("baz.md", "y")]),
        ],
    );
    assert_eq!(clash.skills.len(), 1);
    assert!(
        clash.skipped[0].contains("already has"),
        "{:?}",
        clash.skipped
    );
    // A skill named like pacer's own, a missing embedded file, an over-size and an empty body.
    let bad = skills_for(
        &ctx,
        &[
            source("pacer", true, &["pacer"], &[("pacer.md", "x")]),
            source("big", true, &["x"], &[("x.md", &"a".repeat(33 * 1024))]),
            source("gone", true, &["x"], &[]),
            source("blank", true, &["x"], &[("x.md", "  \n")]),
        ],
    );
    assert!(bad.skills.is_empty() && bad.send);
    assert_eq!(bad.skipped.len(), 4, "{:?}", bad.skipped);
    // A plugin whose taken text is missing is held: its name goes on the keep list.
    let held = skills_for(&ctx, &[source("ext", false, &["tool"], &[])]);
    assert_eq!(held.held, ["ext"]);
    assert_eq!(held.keep, ["ext-tool"]);
    assert!(held.skipped[0].contains("is missing"));
    // The taken text is used when it is there; a version change is only a note.
    let taken = w.pacer_home.join("plugin-skills");
    fs::create_dir_all(&taken).unwrap();
    fs::write(
        taken.join("ext.json"),
        json!({"schema": 1, "version": "0.9.0", "skills": [{"name": "tool", "description": "d", "body": "B\n"}], "skipped": []}).to_string(),
    )
    .unwrap();
    let used = skills_for(&ctx, &[source("ext", false, &["tool"], &[])]);
    assert_eq!(used.skills[0].body, "B\n");
    assert!(used.held.is_empty() && used.notes[0].contains("0.9.0"));
    fs::write(taken.join("ext.json"), "{\"schema\": 2}").unwrap();
    let damaged = skills_for(&ctx, &[source("ext", false, &["tool"], &[])]);
    assert!(damaged.skipped[0].contains("is damaged"));
    // The 16 skill cap: the first 16 are kept, the rest are said.
    let many: Vec<SkillSource> = (0..17)
        .map(|i| source(&format!("p{i:02}"), true, &["s"], &[("s.md", "x")]))
        .collect();
    let capped = skills_for(&ctx, &many);
    assert_eq!(capped.skills.len(), 16);
    assert!(capped.skipped[0].contains("16 skill limit"));
}

#[test]
fn selections_name_a_local_planner_with_an_optional_account() {
    let sel = |t: &str| Selection::parse(t);
    assert_eq!(sel("codex").unwrap().account, None);
    assert_eq!(
        sel("claude-code#work").unwrap().account.as_deref(),
        Some("work")
    );
    for bad in ["grok", "codex@box", "codex#", "Codex", "", "nope", "agy"] {
        assert!(sel(bad).is_none(), "{bad}");
    }
    assert!(sel("codex@local").is_some(), "@local is this machine");
}

#[test]
fn install_prints_what_changed_and_uninstall_restores_it() {
    let w = world();
    let ctx = w.ctx(&w.path(), "/opt/pacer/bin/pacer", 1_700_000_000.0);
    fs::create_dir_all(w.home.join(".codex")).unwrap();
    fs::write(w.home.join(".codex/AGENTS.md"), "My notes.\n").unwrap();
    let selection = Selection::parse("codex").unwrap();
    let outcome = install_planner(&ctx, &registry(), &selection, None).unwrap();
    let text = render_install(&outcome);
    assert!(
        text.contains("edited ") && text.contains("AGENTS.md (backup: "),
        "{text}"
    );
    assert!(text.ends_with("Undo with: pacer uninstall codex"), "{text}");
    let agents = fs::read_to_string(w.home.join(".codex/AGENTS.md")).unwrap();
    assert!(agents.starts_with("My notes.") && agents.contains(">>> pacer >>>"));
    assert!(w.log().is_empty(), "no agent CLI ran without --mcp");
    // A second install changes nothing and says so.
    let again = install_planner(&ctx, &registry(), &selection, None).unwrap();
    assert!(
        render_install(&again).starts_with("already installed, nothing changed"),
        "{}",
        render_install(&again)
    );
    let report = uninstall_planner(&ctx, &registry(), &selection)
        .unwrap()
        .unwrap();
    let said = render_uninstall(&report);
    assert!(said.contains("AGENTS.md"), "{said}");
    assert_eq!(
        fs::read_to_string(w.home.join(".codex/AGENTS.md")).unwrap(),
        "My notes.\n"
    );
    assert!(
        uninstall_planner(&ctx, &registry(), &selection)
            .unwrap()
            .is_none()
    );
}

#[test]
fn an_unknown_account_is_refused_before_anything_is_written() {
    let w = world();
    let ctx = w.ctx(&w.path(), "/opt/pacer/bin/pacer", 1.0);
    let selection = Selection::parse("codex#nobody").unwrap();
    let error = install_planner(&ctx, &registry(), &selection, None).unwrap_err();
    assert!(
        error.message.contains("nobody") || error.message.contains("strategy"),
        "{error:?}"
    );
    assert!(!w.home.join(".codex").exists());
}

#[test]
fn the_record_of_an_account_is_found_under_either_key() {
    use pacer_agent_connect::record::PlannerRecord;
    let rec = |account: Option<&str>| {
        let mut r = PlannerRecord::new("x", 1, &["pacer".to_string()]);
        r.account = account.map(str::to_string);
        r
    };
    let sel = Selection::parse("claude-code#work").unwrap();
    let mut records = std::collections::BTreeMap::new();
    assert_eq!(
        record_key(&records, &sel),
        "claude-code#work",
        "nothing recorded yet"
    );
    records.insert("claude-code".to_string(), rec(Some("work")));
    assert_eq!(
        record_key(&records, &sel),
        "claude-code",
        "the default record is that account's"
    );
    records.insert("claude-code#work".to_string(), rec(Some("work")));
    assert_eq!(record_key(&records, &sel), "claude-code#work");
    assert_eq!(
        record_key(&records, &Selection::parse("claude-code").unwrap()),
        "claude-code"
    );
}

fn states(rows: &[pacer_planners::reconcile::IntegrationResult]) -> Vec<(String, &'static str)> {
    rows.iter().map(|r| (r.target.clone(), r.state)).collect()
}

#[test]
fn a_refresh_reports_current_refreshed_or_conflict_and_never_overwrites_an_edit() {
    let w = world();
    let reg = registry();
    let old = w.ctx(&w.path(), "/opt/pacer/old/pacer", 1_700_000_000.0);
    // Nothing connected: no rows.
    assert!(reconcile_integrations(&old, &reg, None).unwrap().is_empty());
    install_planner(&old, &reg, &Selection::parse("codex").unwrap(), None).unwrap();
    install_planner(&old, &reg, &Selection::parse("cursor").unwrap(), None).unwrap();
    // The first refresh records the fingerprint of the install; the second finds nothing to do.
    let rows = reconcile_integrations(&old, &reg, None).unwrap();
    assert_eq!(
        states(&rows),
        [
            ("codex".to_string(), "refreshed"),
            ("cursor".to_string(), "refreshed")
        ]
    );
    let rows = reconcile_integrations(&old, &reg, None).unwrap();
    assert_eq!(
        states(&rows),
        [
            ("codex".to_string(), "current"),
            ("cursor".to_string(), "current")
        ]
    );
    // A newer binary: the hook commands change to it.
    let new = w.ctx(&w.path(), "/opt/pacer/new/pacer", 1_700_000_100.0);
    let rows = reconcile_integrations(&new, &reg, None).unwrap();
    assert!(rows.iter().all(|r| r.state == "refreshed"), "{rows:?}");
    let hooks = fs::read_to_string(w.home.join(".codex/hooks.json")).unwrap();
    assert!(hooks.contains("/opt/pacer/new/pacer") && !hooks.contains("/opt/pacer/old/pacer"));
    // A target of one record.
    let one = reconcile_integrations(&new, &reg, Some("cursor")).unwrap();
    assert_eq!(states(&one), [("cursor".to_string(), "current")]);
    // The person edits inside the block pacer manages: a conflict row, the file untouched.
    let agents = w.home.join(".codex/AGENTS.md");
    let text = fs::read_to_string(&agents).unwrap();
    let edited = text.replacen("This applies only", "I changed this: applies only", 1);
    assert_ne!(edited, text);
    fs::write(&agents, &edited).unwrap();
    let newer = w.ctx(&w.path(), "/opt/pacer/newer/pacer", 1_700_000_200.0);
    let rows = reconcile_integrations(&newer, &reg, None).unwrap();
    let codex = rows.iter().find(|r| r.target == "codex").unwrap();
    assert_eq!(codex.state, "conflict");
    assert!(
        codex
            .detail
            .as_deref()
            .unwrap()
            .contains("managed integration content changed")
    );
    assert_eq!(
        codex.hint.as_deref(),
        Some(
            "Preserve your customizations, then reconnect the intended integration with pacer install codex"
        )
    );
    assert_eq!(codex.to_json()["code"], "conflict");
    assert_eq!(
        fs::read_to_string(&agents).unwrap(),
        edited,
        "the edit is kept"
    );
    assert_eq!(
        rows.iter().find(|r| r.target == "cursor").unwrap().state,
        "refreshed"
    );
    assert!(w.log().is_empty(), "a refresh never runs an agent command");
}

#[test]
fn a_record_whose_account_changed_is_a_conflict_row_not_a_failure_of_the_run() {
    let w = world();
    let reg = registry();
    let ctx = w.ctx(&w.path(), "/opt/pacer/bin/pacer", 1_700_000_000.0);
    install_planner(&ctx, &reg, &Selection::parse("codex").unwrap(), None).unwrap();
    // Rename the record's key: its identity no longer matches.
    let manifest = w.pacer_home.join("install-manifest.json");
    let text = fs::read_to_string(&manifest)
        .unwrap()
        .replace("\"codex\": {", "\"codex#ghost\": {");
    fs::write(&manifest, text).unwrap();
    let rows = reconcile_integrations(&ctx, &reg, None).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, "conflict");
    assert!(rows[0].detail.is_some());
}

fn disconnect(
    w: &World,
    reg: &pacer_agent_connect::ops::Registry,
) -> Result<Value, pacer_foundation::api::CoreError> {
    let ctx = w.ctx(&w.path(), "/opt/pacer/bin/pacer", 1.0);
    pacer_agent_connect::ops::run_effect(
        &ctx,
        reg,
        &json!({"kind": "disconnect", "params": {"agent": "codex"}}),
    )
}

#[test]
fn disconnect_removes_every_record_and_lists_them() {
    let w = world();
    let reg = registry();
    let ctx = w.ctx(&w.path(), "/opt/pacer/bin/pacer", 1.0);
    let work = w.home.join("work-codex");
    fs::write(
        w.pacer_home.join("strategy.yaml"),
        format!(
            "planner: codex#work\naccounts:\n  work:\n    kind: codex\n    home: {}\nrunners:\n  codex#work: {{}}\n",
            work.display()
        ),
    )
    .unwrap();
    install_planner(&ctx, &reg, &Selection::parse("codex#work").unwrap(), None).unwrap();
    install_planner(&ctx, &reg, &Selection::parse("codex").unwrap(), None).unwrap();
    let out = disconnect(&w, &reg).unwrap();
    let mut records: Vec<String> = serde_json::from_value(out["records"].clone()).unwrap();
    records.sort();
    assert_eq!(records, ["codex", "codex#work"], "{out}");
    assert!(out.get("failed").is_none(), "{out}");
    assert!(!work.join("skills/pacer/SKILL.md").exists());
    assert!(!w.home.join(".codex/skills/pacer/SKILL.md").exists());
}

#[test]
fn an_orphaned_account_record_is_reported_and_the_others_are_still_removed() {
    let w = world();
    let reg = registry();
    let ctx = w.ctx(&w.path(), "/opt/pacer/bin/pacer", 1.0);
    let work = w.home.join("work-codex");
    let strategy = w.pacer_home.join("strategy.yaml");
    fs::write(
        &strategy,
        format!(
            "planner: codex#work\naccounts:\n  work:\n    kind: codex\n    home: {}\nrunners:\n  codex#work: {{}}\n",
            work.display()
        ),
    )
    .unwrap();
    install_planner(&ctx, &reg, &Selection::parse("codex#work").unwrap(), None).unwrap();
    install_planner(&ctx, &reg, &Selection::parse("codex").unwrap(), None).unwrap();
    // The account leaves strategy.yaml: its record now points outside the agent's folders.
    fs::write(&strategy, "planner: codex\n").unwrap();
    let out = disconnect(&w, &reg).unwrap();
    assert_eq!(out["records"], json!(["codex"]), "{out}");
    let failed = out["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 1, "{out}");
    assert_eq!(failed[0]["record"], "codex#work");
    assert!(failed[0]["message"].as_str().is_some_and(|m| !m.is_empty()));
    assert!(
        !w.home.join(".codex/skills/pacer/SKILL.md").exists(),
        "the default record was removed"
    );
    let manifest = fs::read_to_string(w.pacer_home.join("install-manifest.json")).unwrap();
    assert!(manifest.contains("codex#work"), "the orphan stays recorded");
}

fn tokio_call(ctx: &Ctx, params: Value) -> Result<Value, pacer_foundation::api::CoreError> {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(pacer_planners::detect::agent_detect(ctx, params))
}

#[test]
fn detect_params_follow_the_published_schema() {
    let w = world();
    let ctx = w.ctx("", "/x", 0.0);
    let message = |params| tokio_call(&ctx, params).unwrap_err().message;
    assert_eq!(
        message(json!([])),
        "params: Invalid input: expected object, received array"
    );
    assert_eq!(
        message(json!({"host": 1})),
        "host: Invalid input: expected string, received number"
    );
    assert_eq!(
        message(json!({"host": ""})),
        "host: Too small: expected string to have >=1 characters"
    );
    assert_eq!(
        message(json!({"host": "x".repeat(129)})),
        "host: Too big: expected string to have <=128 characters"
    );
}

#[test]
fn a_cache_entry_written_by_the_typescript_host_answers_with_its_rows() {
    use sha2::{Digest, Sha256};
    let w = world();
    let stub = |name: &str| {
        script(&w.bin, name, "echo probed >> \"$HOME/calls.log\"\nexit 1");
        w.bin.join(name).to_string_lossy().into_owned()
    };
    let (claude, cursor) = (stub("claude"), stub("cursor"));
    let path = w.path();
    let ctx = w.ctx(&path, "/x", 5000.0);
    // The key and the entry exactly as `src/install/detect.ts` writes them.
    let key = json!([
        [{"name": "claude", "path": claude}, null, {"name": "cursor", "path": cursor}, null],
        path,
        null
    ]);
    let rows = json!([{"agent": "claude-code", "found": true, "marker": "from-ts"}]);
    fs::create_dir_all(w.pacer_home.join("cache")).unwrap();
    fs::write(
        w.pacer_home.join("cache").join(format!(
            "agent-detect-{}.json",
            hex::encode(Sha256::digest(key.to_string()))
        )),
        json!({"at": 4000, "rows": rows}).to_string(),
    )
    .unwrap();
    let got = tokio_call(&ctx, json!({})).unwrap();
    assert_eq!(got, rows);
    assert!(w.log().is_empty(), "no probe ran");
}

#[test]
fn missing_codex_returns_its_hint_and_writes_only_the_detection_cache() {
    let w = world();
    let ctx = w.ctx(&w.path(), "/opt/pacer/bin/pacer", 1.0);
    let rows = detect_agents(&ctx, None);
    assert_eq!(row(&rows, "codex")["found"], false);
    assert_eq!(
        row(&rows, "codex")["install_hint"],
        "npm install -g @openai/codex"
    );
    assert_eq!(fs::read_dir(&w.home).unwrap().count(), 0);
    let entries: Vec<_> = fs::read_dir(&w.pacer_home)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(entries, ["cache"]);
    assert_eq!(fs::read_dir(w.pacer_home.join("cache")).unwrap().count(), 1);
    assert!(w.log().is_empty());
}
