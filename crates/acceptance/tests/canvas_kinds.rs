//! N6b: `canvas.kind.{list,enable,disable,start,build}` and `canvas.url.report` with the
//! TypeScript core off. The kind comes from a fixture plugin (`fx-design`, a `/bin/sh` program in
//! the sandbox's own `PACER_HOME`) with a `canvasCheck` contribution, as the bundled design
//! plugin has in TypeScript.
//!
//! The expected texts, codes and shapes come from `src/canvas/kinds.ts`, `start.ts`, `build.ts`
//! and `src/api/ops-canvas.ts`, and from the cases of `test/canvas-design-enable.test.ts`,
//! `test/canvas-design-start.test.ts` and `test/canvas-design-build.test.ts`, which run the
//! same operations against the TypeScript core.
#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command, time::Duration};

const STRATEGY: &str =
    "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\n";
const SCRIPT: &str = r#"#!/bin/sh
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
while IFS= read -r line; do
  case "$line" in *'"method":"$/cancel"'*) continue;; esac
  id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
  case "$line" in
    *'"method":"plugin.hello"'*)
      reply "$id" "{\"id\":\"$PACER_PLUGIN_ID\",\"version\":\"1.0.0\",\"protocol\":\"$PACER_PLUGIN_PROTOCOL\",\"contributes\":[]}";;
    *'"method":"workflow.definitions"'*)
      after=$(printf '%s' "$line" | grep -o '"after":"[^"]*"' | cut -d'"' -f4)
      reply "$id" "$(cat "page-${after:-0}.json")";;
    *'"method":"canvas.check"'*) reply "$id" '{"findings":[]}';;
    *'"method":"mcpTool.call"'*) printf '%s\n' "$line" > last-call.txt; reply "$id" "$(cat handoff-reply.json)";;
    *) reply "$id" '{}';;
  esac
done
"#;
const FLOW: &str = "id: fx-design/flow\nversion: 1\nentry: q\nsteps:\n  q:\n    type: human\n    decision: must\n    question:\n      text: Go on?\n      kind: yes_no\n  done:\n    type: end\nedges:\n  - [q, done]\n";

fn sandbox() -> Sandbox {
    let mut opts = Opts::core_off();
    opts.strategy_yaml = Some(STRATEGY.into());
    let mut sb = Sandbox::new(opts);
    sb.set_env("PACER_LOGIN_ENV", "off");
    sb.set_env("PACER_TEST_CANVAS_CHECKS_PAUSED", "1");
    sb
}

fn install(sb: &Sandbox, handoff_tool: bool) {
    let root = sb.pacer_home().join("plugins");
    let dir = root.join("fx-design");
    fs::create_dir_all(&dir).unwrap();
    for path in [&root, &dir] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut kind = json!({
        "id": "design", "title": "Design", "startWorkflow": "fx-design/flow",
        "startVariants": {"1": "fx-design/flow-single", "2": "fx-design/flow"}
    });
    if handoff_tool {
        kind["handoffTool"] = json!("handoff");
    }
    let manifest = json!({
        "id": "fx-design", "version": "1.0.0", "publisher": "fixture", "host": ">=1.13.0",
        "tier": "free", "reentrant": false, "entry": "run.sh",
        "capabilities": [{"name": "log"}],
        "contributes": {
            "canvasCheck": {"kind": kind},
            "mcpTools": [{"name": "handoff", "description": "Hand off boards.", "inputSchema": {"type": "object"}}],
            "commands": [{"name": "verify", "summary": "Verify."}],
            "workflow": {"flow": {}, "flow-single": {}}
        }
    });
    let write = |name: &str, text: &str, perm: u32| {
        fs::write(dir.join(name), text).unwrap();
        fs::set_permissions(dir.join(name), fs::Permissions::from_mode(perm)).unwrap();
    };
    write("pacer-plugin.json", &manifest.to_string(), 0o644);
    write("run.sh", SCRIPT, 0o755);
    let single = FLOW.replace("fx-design/flow", "fx-design/flow-single");
    write(
        "page-0.json",
        &json!({"workflows": [{"name": "flow", "version": 1, "source": FLOW, "prompts": {}}], "next": "1"}).to_string(),
        0o644,
    );
    write(
        "page-1.json",
        &json!({"workflows": [{"name": "flow-single", "version": 1, "source": single, "prompts": {}}]}).to_string(),
        0o644,
    );
}

fn ok(sb: &Sandbox, s: &Service, op: &str, p: Value) -> Value {
    let r = sb.http(s, op, p);
    assert_eq!(r.status, 200, "{op}: {}", r.body);
    r.json()["result"].clone()
}

/// An agent (no person session) calling `op`: the error object.
fn refused(sb: &Sandbox, s: &Service, op: &str, p: Value) -> Value {
    let r = sb.http(s, op, p);
    assert_ne!(r.status, 200, "{op} was answered: {}", r.body);
    r.json()["error"].clone()
}

const TOKEN: &str = "cd";

fn session(sb: &Sandbox) -> String {
    let token = TOKEN.repeat(32);
    let hash = format!("{:x}", Sha256::digest(token.as_bytes()));
    fs::create_dir_all(sb.pacer_home().join("app")).unwrap();
    fs::write(
        sb.pacer_home().join("app/sessions.json"),
        json!([{"hash": hash, "expiresAt": 4102444800.0}]).to_string(),
    )
    .unwrap();
    token
}

/// The person's own call: the app's session cookie.
fn person(sb: &Sandbox, s: &Service, op: &str, p: Value) -> pacer_acceptance::HttpReply {
    let token = session(sb);
    let body = p.to_string();
    sb.http_request(
        s,
        "POST",
        &format!("/v3/ops/{op}"),
        &[
            ("content-type", "application/json"),
            ("x-pacer-session", &token),
        ],
        Some(body.as_bytes()),
    )
}

fn person_ok(sb: &Sandbox, s: &Service, op: &str, p: Value) -> Value {
    let r = person(sb, s, op, p);
    assert_eq!(r.status, 200, "{op}: {}", r.body);
    r.json()["result"].clone()
}

fn person_err(sb: &Sandbox, s: &Service, op: &str, p: Value) -> Value {
    let r = person(sb, s, op, p);
    assert_ne!(r.status, 200, "{op} was answered: {}", r.body);
    r.json()["error"].clone()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn wait_flow(sb: &Sandbox, s: &Service) {
    assert!(
        sb.wait_until(Duration::from_secs(30), || {
            let rows = ok(sb, s, "workflow.list", json!({}));
            rows.as_array()
                .unwrap()
                .iter()
                .any(|r| r["id"] == "fx-design/flow" && r["disabled"] == false)
                && rows
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|r| r["id"] == "fx-design/flow-single")
        }),
        "the kind's workflows were not synced"
    );
}

fn kind(sb: &Sandbox, s: &Service) -> Value {
    ok(sb, s, "canvas.kind.list", json!({}))["kinds"][0].clone()
}

#[test]
fn list_preview_enable_and_disable_are_the_persons_one_step() {
    let sb = sandbox();
    install(&sb, true);
    let s = sb.serve();
    let off = kind(&sb, &s);
    assert_eq!(off["kind"], "design");
    assert_eq!(off["title"], "Design");
    assert_eq!(off["plugin"], "fx-design");
    assert_eq!(off["enabled"], false);
    assert_eq!(off["tools"], json!([]));
    assert_eq!(off["commands"], json!([]));
    assert_eq!(off["skills"], json!([]));
    assert_eq!(off["startWorkflow"], "fx-design/flow");
    assert_eq!(
        off["startVariants"],
        json!({"1": "fx-design/flow-single", "2": "fx-design/flow"})
    );
    assert_eq!(off["handoffTool"], "handoff");

    // Turning a kind on or off is for the person; an agent gets the refusal text of TypeScript.
    let words = "Turning a canvas kind on or off is for the person, in their own terminal (pacer canvas enable <kind>): it enables a plugin, lets planner sessions use its tools and installs its skill.";
    for op in ["canvas.kind.enable", "canvas.kind.disable"] {
        let e = refused(&sb, &s, op, json!({"kind": "design"}));
        assert_eq!(
            (e["code"].as_str(), e["message"].as_str()),
            (Some("not_allowed"), Some(words)),
            "{op}"
        );
    }
    assert_eq!(
        refused(
            &sb,
            &s,
            "canvas.kind.enable",
            json!({"kind": "design", "extra": 1})
        )["code"],
        "invalid_input"
    );
    assert_eq!(
        refused(
            &sb,
            &s,
            "canvas.kind.enable",
            json!({"kind": "no-such-kind", "preview": true})
        )["code"],
        "not_found"
    );
    let missing = refused(
        &sb,
        &s,
        "canvas.kind.enable",
        json!({"kind": "no-such-kind", "preview": true}),
    );
    assert_eq!(
        missing["message"],
        "no plugin offers the canvas kind no-such-kind"
    );
    assert_eq!(missing["hint"], "pacer canvas kinds lists them");
    assert_eq!(
        refused(
            &sb,
            &s,
            "canvas.kind.enable",
            json!({"kind": "X", "preview": true})
        )["code"],
        "invalid_input"
    );

    // A preview changes nothing.
    let preview = ok(
        &sb,
        &s,
        "canvas.kind.enable",
        json!({"kind": "design", "preview": true}),
    );
    assert_eq!(preview["applied"], false);
    assert_eq!(
        preview["will"]["tools"],
        json!(["plugin__fx-design__handoff"])
    );
    assert_eq!(preview["will"]["commands"], json!(["verify"]));
    assert_eq!(preview["will"]["capabilities"], json!(["log"]));
    assert_eq!(preview["will"]["harnessFiles"], json!([]));
    assert!(
        preview["will"]["folders"]["note"]
            .as_str()
            .unwrap()
            .contains("loopback addresses (127.0.0.1, ::1, localhost)")
    );
    assert_eq!(kind(&sb, &s)["enabled"], false);
    assert!(!sb.pacer_home().join("plugin-tools.json").exists());

    // Enable: the plugin is granted, planner sessions get its tools.
    let on = person_ok(&sb, &s, "canvas.kind.enable", json!({"kind": "design"}));
    assert_eq!(on["applied"], true);
    assert_eq!(on["kind"]["enabled"], true);
    assert_eq!(on["kind"]["plugin"], "fx-design");
    assert_eq!(on["kind"]["tools"], json!(["plugin__fx-design__handoff"]));
    assert_eq!(on["kind"]["commands"], json!(["verify"]));
    assert_eq!(on["skillNotes"], json!([]));
    let consent: Value = serde_json::from_str(
        &fs::read_to_string(sb.pacer_home().join("plugin-tools.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(consent["planner"], json!(["fx-design"]));
    let grant = ok(&sb, &s, "plugin.list", json!({}));
    assert!(
        grant["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "fx-design" && p["enabled"] == true),
        "{grant}"
    );
    // The same step again changes nothing.
    assert_eq!(
        person_ok(&sb, &s, "canvas.kind.enable", json!({"kind": "design"}))["applied"],
        true
    );
    // The plugin's workflows follow the enable.
    wait_flow(&sb, &s);

    // Disable reverses it, and the plugin's workflows are disabled.
    let off = person_ok(&sb, &s, "canvas.kind.disable", json!({"kind": "design"}));
    assert_eq!(off["applied"], true);
    assert_eq!(off["kind"]["enabled"], false);
    assert_eq!(off["kind"]["tools"], json!([]));
    let consent: Value = serde_json::from_str(
        &fs::read_to_string(sb.pacer_home().join("plugin-tools.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(consent["planner"], json!([]));
    let defs = ok(&sb, &s, "workflow.list", json!({}));
    assert!(
        defs.as_array()
            .unwrap()
            .iter()
            .filter(|d| d["id"]
                .as_str()
                .is_some_and(|i| i.starts_with("fx-design/")))
            .all(|d| d["disabled"] == true),
        "{defs}"
    );
    assert!(!sb.marker_present(), "the core tripwire ran");
}

#[test]
fn start_names_a_folder_for_each_run_and_registers_the_project() {
    let sb = sandbox();
    install(&sb, true);
    let s = sb.serve();
    let repo = sb.repo().display().to_string();
    let start = |p: Value| person(&sb, &s, "canvas.kind.start", p);
    let err = |p: Value| {
        let r = start(p);
        assert_ne!(r.status, 200, "{}", r.body);
        r.json()["error"].clone()
    };

    // A kind that is off is not started, and only the person starts one.
    let off = err(json!({"kind": "design", "repo": repo, "brief": "A pricing page"}));
    assert_eq!(
        (
            off["code"].as_str(),
            off["message"].as_str(),
            off["hint"].as_str()
        ),
        (
            Some("not_allowed"),
            Some("Turn on Design first"),
            Some("pacer canvas enable design")
        )
    );
    assert!(!sb.repo().join("design").exists());
    let words = "Starting a run from a canvas kind is for the person: the run spends their agents' time. Agents inside a run never start another this way.";
    let agent = refused(
        &sb,
        &s,
        "canvas.kind.start",
        json!({"kind": "design", "repo": repo, "brief": "x"}),
    );
    assert_eq!(
        (agent["code"].as_str(), agent["message"].as_str()),
        (Some("not_allowed"), Some(words))
    );
    assert_eq!(
        err(json!({"kind": "no-such-kind", "repo": repo, "brief": "x"}))["code"],
        "not_found"
    );

    person_ok(&sb, &s, "canvas.kind.enable", json!({"kind": "design"}));
    wait_flow(&sb, &s);

    let first = person_ok(
        &sb,
        &s,
        "canvas.kind.start",
        json!({"kind": "design", "repo": repo, "brief": "A pricing page", "title": "Pricing  Page!"}),
    );
    let second = person_ok(
        &sb,
        &s,
        "canvas.kind.start",
        json!({"kind": "design", "repo": repo, "brief": "A pricing page", "title": "Pricing  Page!"}),
    );
    assert_eq!(first["workflow"], "fx-design/flow");
    assert_eq!(first["kind"], "design");
    assert_eq!(first["variants"], 2);
    assert_eq!(first["project_path"], "design/pricing-page/");
    assert_eq!(second["project_path"], "design/pricing-page-2/");
    let run_id = first["run_id"].as_str().unwrap();
    assert!(run_id.starts_with("run_"));
    assert_ne!(first["run_id"], second["run_id"]);
    assert_eq!(first["run"]["id"], first["run_id"]);
    // The folder is on the first line of the brief, where the run's first step reads it.
    let run = ok(&sb, &s, "run.get", json!({"id": run_id}));
    let brief = run["run"]["brief"].as_str().unwrap();
    assert_eq!(
        brief.lines().next().unwrap(),
        "Project folder: design/pricing-page/"
    );
    assert!(brief.contains("A pricing page"));
    // The run's project is registered at once and linked to the run.
    let projects = ok(&sb, &s, "canvas.project.list", json!({}));
    assert!(
        projects.to_string().contains("Pricing  Page!"),
        "{projects}"
    );

    // A folder that exists is skipped, the slug is cut at 48 characters, a title with no letters
    // or digits falls back to the kind id.
    fs::create_dir_all(sb.repo().join("design/pricing-page-3")).unwrap();
    let third = person_ok(
        &sb,
        &s,
        "canvas.kind.start",
        json!({"kind": "design", "repo": repo, "brief": "again", "title": "Pricing Page"}),
    );
    assert_eq!(third["project_path"], "design/pricing-page-4/");
    let long = person_ok(
        &sb,
        &s,
        "canvas.kind.start",
        json!({"kind": "design", "repo": repo, "brief": "x", "title": "A".repeat(100)}),
    );
    assert_eq!(long["project_path"], format!("design/{}/", "a".repeat(48)));
    let bare = person_ok(
        &sb,
        &s,
        "canvas.kind.start",
        json!({"kind": "design", "repo": repo, "brief": "x", "title": "***"}),
    );
    assert_eq!(bare["project_path"], "design/design/");

    // A brief's own `Project folder:` line is only text.
    let quoted = person_ok(
        &sb,
        &s,
        "canvas.kind.start",
        json!({"kind": "design", "repo": repo, "brief": "Project folder: elsewhere/\nmore", "title": "quote"}),
    );
    let run = ok(&sb, &s, "run.get", json!({"id": quoted["run_id"]}));
    let brief = run["run"]["brief"].as_str().unwrap();
    assert!(
        brief.starts_with(
            "Project folder: design/quote/\n\nProject folder (quoted from the brief): elsewhere/"
        ),
        "{brief}"
    );

    // The variant count picks the definition; anything else is refused.
    assert_eq!(
        person_ok(
            &sb,
            &s,
            "canvas.kind.start",
            json!({"kind": "design", "repo": repo, "brief": "x", "inputs": {"variants": 1}})
        )["workflow"],
        "fx-design/flow-single"
    );
    assert_eq!(
        person_ok(
            &sb,
            &s,
            "canvas.kind.start",
            json!({"kind": "design", "repo": repo, "brief": "x", "inputs": {"variants": "2"}})
        )["variants"],
        2
    );
    for bad in [json!(4), json!(0), json!(1.5), json!("many"), json!(-1)] {
        let e =
            err(json!({"kind": "design", "repo": repo, "brief": "x", "inputs": {"variants": bad}}));
        assert_eq!(e["code"], "invalid_input", "{bad}");
        assert!(
            e["message"]
                .as_str()
                .unwrap()
                .contains("variants is 1 to 2"),
            "{bad}: {e}"
        );
        assert_eq!(e["hint"], "inputs: variants=2");
    }
    let unknown =
        err(json!({"kind": "design", "repo": repo, "brief": "x", "inputs": {"colour": "red"}}));
    assert_eq!(unknown["message"], "Design takes no run input named colour");
    assert_eq!(
        err(json!({"kind": "design", "repo": "/no/such/repo", "brief": "x"}))["message"],
        "the repository /no/such/repo does not exist"
    );
    assert!(!sb.marker_present(), "the core tripwire ran");
}

fn project_with_board(sb: &Sandbox, s: &Service) -> (String, Value) {
    let root = sb.repo().join("design/ui");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("canvas.json"), json!({"v": 1, "name": "UI", "kind": "design", "boards": [{"id": "one", "file": "one.html", "title": "One", "x": 0, "y": 0, "w": 320, "h": 600, "status": "draft"}]}).to_string()).unwrap();
    fs::write(root.join("one.html"), "first").unwrap();
    let state = ok(sb, s, "canvas.project.open", json!({"path": root}));
    (state["project"]["id"].as_str().unwrap().to_owned(), state)
}

fn approve(sb: &Sandbox, s: &Service, id: &str) {
    let rev = ok(sb, s, "canvas.project.get", json!({"id": id}))["project"]["rev"].clone();
    person_ok(
        sb,
        s,
        "canvas.board.set",
        json!({"id": id, "board": "one", "status": "approved", "override_findings": true, "expect_rev": rev}),
    );
}

#[test]
fn build_seeds_the_run_branch_and_leaves_the_checkout_alone() {
    let sb = sandbox();
    install(&sb, true);
    let s = sb.serve();
    person_ok(&sb, &s, "canvas.kind.enable", json!({"kind": "design"}));
    wait_flow(&sb, &s);
    let (id, _) = project_with_board(&sb, &s);
    let repo = sb.repo();
    let reply = json!({"content": [{"type": "text", "text": json!({
        "files": [{"path": "handoff/one.md", "text": "# Build the one board\n"}, {"path": "handoff/one.accept.json", "text": "{}\n"}],
        "boards": [{"board": "one", "hash": "a".repeat(64), "verify": true}]
    }).to_string()}], "isError": false});
    fs::write(
        sb.pacer_home().join("plugins/fx-design/handoff-reply.json"),
        reply.to_string(),
    )
    .unwrap();

    // Only the person builds, and the boards must be approved by the service's records.
    let words = "Starting a build run from approved boards is for the person (pacer canvas build <id> <board>...): it runs a workflow on their repository.";
    let agent = refused(
        &sb,
        &s,
        "canvas.kind.build",
        json!({"id": id, "boards": ["one"]}),
    );
    assert_eq!(
        (agent["code"].as_str(), agent["message"].as_str()),
        (Some("not_allowed"), Some(words))
    );
    let build = |p: Value| person(&sb, &s, "canvas.kind.build", p);
    let err = |p: Value| {
        let r = build(p);
        assert_ne!(r.status, 200, "{}", r.body);
        r.json()["error"].clone()
    };
    let unknown = err(json!({"id": id, "boards": ["one"], "workflow": "nope/none"}));
    assert_eq!(unknown["code"], "not_found");
    assert!(
        unknown["message"]
            .as_str()
            .unwrap()
            .starts_with("unknown workflow 'nope/none'. Installed workflows: "),
        "{unknown}"
    );
    let unapproved = err(json!({"id": id, "boards": ["one"], "workflow": "fx-design/flow"}));
    assert_eq!(unapproved["code"], "conflict");
    assert_eq!(
        unapproved["message"],
        "board one is not approved (shown as draft)"
    );
    assert_eq!(
        unapproved["hint"],
        format!("A person approves it first: pacer canvas board set {id} one --status approved")
    );
    assert_eq!(
        err(json!({"id": id, "boards": ["ghost"], "workflow": "fx-design/flow"}))["message"],
        "unknown board ghost"
    );

    approve(&sb, &s, &id);
    // The design is not committed yet: the run builds from the committed boards.
    let uncommitted = err(json!({"id": id, "boards": ["one"], "workflow": "fx-design/flow"}));
    assert_eq!(uncommitted["code"], "conflict", "{uncommitted}");
    assert!(
        uncommitted["message"]
            .as_str()
            .unwrap()
            .starts_with("commit the design first: design/ui/"),
        "{uncommitted}"
    );
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "design"]);
    let head = git(&repo, &["rev-parse", "HEAD"]);

    let built = person_ok(
        &sb,
        &s,
        "canvas.kind.build",
        json!({"id": id, "boards": ["one"], "workflow": "fx-design/flow"}),
    );
    assert_eq!(built["workflow"], "fx-design/flow");
    assert_eq!(built["boards"], json!(["one"]));
    assert_eq!(
        built["handoff"],
        json!([
            "design/ui/handoff/one.md",
            "design/ui/handoff/one.accept.json"
        ])
    );
    let run = &built["run"];
    let branch = run["branch"].as_str().unwrap();
    assert!(branch.starts_with("pacer/run-"), "{run}");
    assert_eq!(run["baseRef"], "main");
    assert_eq!(run["baseSha"], head.as_str());
    assert_eq!(run["title"], "Build one from the handoff");
    let brief = run["brief"].as_str().unwrap();
    assert!(brief.starts_with(&format!("Build the approved screens of the canvas project \"UI\" ({id}) as the product's real UI. Boards: one.")), "{brief}");
    assert!(brief.contains("- design/ui/handoff/one.md"));
    assert!(brief.contains(&format!("- board one (content aaaaaaaaaaaa): `pacer x fx-design verify --project {id} --board one --url http://127.0.0.1:<port>/`")));
    // The run branch is the base plus one commit with the handoff; the checkout is untouched.
    assert_eq!(git(&repo, &["rev-parse", &format!("{branch}~1")]), head);
    assert_eq!(
        git(
            &repo,
            &["show", &format!("{branch}:design/ui/handoff/one.md")]
        ),
        "# Build the one board"
    );
    assert_eq!(
        git(&repo, &["log", "-1", "--format=%s", branch]),
        "design: hand off one for the build run"
    );
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&repo, &["status", "--porcelain"]), "");
    assert!(!repo.join("design/ui/handoff").exists());
    // The handoff tool was called as the person's own tool call, writing nothing.
    let call = fs::read_to_string(sb.pacer_home().join("plugins/fx-design/last-call.txt")).unwrap();
    assert!(call.contains("\"write\":false"), "{call}");

    // A double submit finds the first one's run.
    let again = person_ok(
        &sb,
        &s,
        "canvas.kind.build",
        json!({"id": id, "boards": ["one"], "workflow": "fx-design/flow"}),
    );
    assert_eq!(again["run"]["id"], run["id"]);

    // The default workflow is `pacer-dev`'s: with that plugin off it is not one to start.
    person_ok(&sb, &s, "plugin.disable", json!({"id": "pacer-dev"}));
    let gone = person(
        &sb,
        &s,
        "canvas.kind.build",
        json!({"id": id, "boards": ["one"]}),
    );
    assert_eq!(gone.status, 404, "{}", gone.body);
    let gone = &gone.json()["error"];
    assert_eq!(gone["code"], "not_found", "{gone}");
    assert_eq!(
        gone["message"],
        "the default build workflow pacer-dev/feature is not installed. Installed workflows: fx-design/flow, fx-design/flow-single"
    );
    assert_eq!(gone["hint"], "Name one with --workflow <id>.");
    person_ok(&sb, &s, "plugin.enable", json!({"id": "pacer-dev"}));

    // A file added to the project after the commit is a design the run would not build from; a
    // changed board is first refused as no longer approved.
    fs::write(repo.join("design/ui/extra.txt"), "second").unwrap();
    let dirty = err(json!({"id": id, "boards": ["one"], "workflow": "fx-design/flow"}));
    assert_eq!(
        dirty["message"],
        "commit the design first: design/ui/extra.txt"
    );
    assert!(!sb.marker_present(), "the core tripwire ran");
}

#[test]
fn a_kind_without_a_handoff_tool_cannot_build() {
    let sb = sandbox();
    install(&sb, false);
    let s = sb.serve();
    person_ok(&sb, &s, "canvas.kind.enable", json!({"kind": "design"}));
    wait_flow(&sb, &s);
    let (id, _) = project_with_board(&sb, &s);
    approve(&sb, &s, &id);
    let r = person(
        &sb,
        &s,
        "canvas.kind.build",
        json!({"id": id, "boards": ["one"], "workflow": "fx-design/flow"}),
    );
    assert_ne!(r.status, 200, "{}", r.body);
    let e = r.json()["error"].clone();
    assert_eq!(e["code"], "invalid_input");
    assert_eq!(
        e["message"],
        "the canvas kind design offers no handoff tool, so nothing can be built from its boards"
    );
}

#[test]
fn url_report_is_the_persons_and_answers_no_renderer() {
    let sb = sandbox();
    install(&sb, true);
    let s = sb.serve();
    let (id, _) = project_with_board(&sb, &s);
    let words = "Loading a built screen in a browser is for the person; agents verify a screen with the design plugin's verify tool.";
    let call = json!({"id": id, "board": "one", "url": "http://127.0.0.1:5173/"});
    let agent = refused(&sb, &s, "canvas.url.report", call.clone());
    assert_eq!(
        (agent["code"].as_str(), agent["message"].as_str()),
        (Some("not_allowed"), Some(words))
    );
    assert_eq!(
        person_err(
            &sb,
            &s,
            "canvas.url.report",
            json!({"id": "cnv_aaaaaaaaaa", "board": "one", "url": "http://127.0.0.1:1/"})
        )["code"],
        "not_found"
    );
    assert_eq!(
        person_err(
            &sb,
            &s,
            "canvas.url.report",
            json!({"id": id, "board": "ghost", "url": "http://127.0.0.1:1/"})
        )["code"],
        "not_found"
    );
    let lan = person_err(
        &sb,
        &s,
        "canvas.url.report",
        json!({"id": id, "board": "one", "url": "http://192.168.1.5:3000/"}),
    );
    assert_eq!(lan["code"], "invalid_input");
    assert_eq!(
        lan["message"],
        "only this machine's own loopback addresses are verified"
    );
    let https = person_err(
        &sb,
        &s,
        "canvas.url.report",
        json!({"id": id, "board": "one", "url": "https://localhost:3000/"}),
    );
    assert_eq!(https["message"], "https: addresses are not verified");
    let port = person_err(
        &sb,
        &s,
        "canvas.url.report",
        json!({"id": id, "board": "one", "url": "http://127.0.0.1:99999/"}),
    );
    assert_eq!(port["message"], "that is not a URL");
    let long = person_err(
        &sb,
        &s,
        "canvas.url.report",
        json!({"id": id, "board": "one", "url": format!("http://127.0.0.1:1/{}", "a".repeat(2100))}),
    );
    // The generated parameter schema stops it first, as TypeScript's does.
    assert_eq!(long["code"], "invalid_input");
    assert!(long["message"].as_str().unwrap().contains("2048"));
    // `new URL` takes an uppercase scheme and host: it reaches the renderer answer.
    let upper = person_err(
        &sb,
        &s,
        "canvas.url.report",
        json!({"id": id, "board": "one", "url": "HTTP://LOCALHOST:3000/"}),
    );
    assert_eq!(upper["data"]["reason"], "no_renderer");
    assert_eq!(upper["message"], "no_renderer");
    assert!(
        upper["hint"]
            .as_str()
            .unwrap()
            .starts_with("Screenshots need Chrome")
    );
    let none = person_err(&sb, &s, "canvas.url.report", call);
    assert_eq!(none["code"], "unavailable");
    assert_eq!(none["data"]["reason"], "no_renderer");
}
