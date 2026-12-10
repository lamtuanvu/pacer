# Plugins, accounts and first-party adapters (Rust build, step 2)

Date: 2026-12-10

Status: Proposed. Piece S2.0 of the Rust build (step 2 of 7; the core loop design and amendment 0.30.0 are proposed on the governance branch and are cited here by name). Intent first: this spec states what the Rust service does, not what TypeScript does. Where Rust differs from TypeScript, the [drop list](#7-drop-list) says so. Nothing here is in force until the maintainer merges it. The governance change it needs is a separate proposal: [ADR 0037](../decisions/0037-first-party-adapters-widened.md).

Method rules (amendment 0.30.0, proposed): spec first, black-box acceptance with the TypeScript core off (`PACER_CORE=off`), no parity tests as the merge gate, no rollback to TypeScript.

## 1. Scope

This step moves 30 operations (slice S2 in `crates/server/src/op_slices.json`) to Rust and compiles the first-party adapters into the one binary. After it, no Bun child process runs for usage, classifier, notifier, endpoints or SSH, and plugins from outside this repository are served by a Rust registry inside `pacer serve`.

In scope:

- Accounts: add, edit, adopt, remove, list, sign-in, endpoint models and test.
- Runner setup: `runner.add`, `runner.check`, and the executor setup and model-listing operations.
- Endpoint store: keys, endpoint state, the OpenCode config render, launch environment.
- Compiled-in adapters: usage readers beyond the built-in two, classifiers, the OS notifier, the endpoint adapter, the SSH host runner.
- The plugin owner for plugins outside this repository: registry, lifecycle, capability brokers, policy plugins, tools, commands and UI surfaces.

Out of scope (owned elsewhere, referenced only):

| Item | Owner |
|---|---|
| Planner adapter implementations and `agent.*` operations | Step 3 (S4.3, S4.4, S4.5). This spec defines only the trait (section 4.2) |
| Agent launch and drivers, usage store, jobs registry, routing, admission | Step 1 (S1.x) |
| Remote hosts management, discovery, remote attempts | Step 4 (S5.x). This spec supplies the SSH `HostRunner` they consume |
| Assistant backend, workflow plugin kinds beyond the typed calls in S2.14 | Step 5 (S6.x) |
| Orca panel, Orca runners, `agy` | Excluded (decisions A2 and 2026-12-08). `orca_account` is parsed only to be refused |

## 2. Decisions

All accepted by the maintainer on 2026-12-09 as recommended. Numbers are those of the execution plan, section 9.

| # | Decision | Effect in this spec |
|---|---|---|
| B1 | Outside plugins keep a reduced set of extension points; unsupported points are refused at load with a clear message | Section 4.3 |
| B2 | Plugin child processes run only inside `pacer serve` | No owner lease, no `host.sock`, no per-connection owner. Without a service, plugin operations read disk and edit config only |
| B3 | Built-in adapters appear in `plugin.list`, read-only | Section 4.4 |
| B5 | Planner adapters are built with agent-connect (step 3); step 2 defines only the trait | Section 4.2 |
| B12 | An area's TypeScript takes only defect fixes once its first piece starts | Applies from S2.1 |
| B15 | Endpoint discovery over plain http only for loopback and private ranges; https otherwise | S2.6 |
| B17 | The public plugin SDK stays as a package for outside authors, outside the service build; the example plugins move next to it | Section 4.5 |
| A2 | Orca panel retired | Section 1; D4 in the drop list |
| A7 | Classifier bench and shadow mode dropped | D6 in the drop list |

## 3. Operations (30)

Every operation answers natively with the core off. "Piece" is where it becomes fully Rust. Today 18 are selective (Rust answers some inputs), 7 native only through a Core snapshot, 1 pure native, 1 a native refusal, 4 forwarded.

| Operation | What it does | Piece |
|---|---|---|
| `account.add` | Create a Claude, Codex, endpoint or OpenCode-provider account | S2.5 (key store S2.1, `test:true` S2.6) |
| `account.edit` | Edit an endpoint account | S2.5 |
| `account.adopt` | Turn an OpenCode-signed-in provider into a managed endpoint | S2.5 |
| `account.remove` | Remove an account; optionally delete its home after safety checks | S2.5 |
| `account.list` | One row per account: config, folder, usage reading, sign-in, endpoint state | S2.5 |
| `account.signin` | Open `claude` or `codex login` for the account's home | S2.8 |
| `account.models` | List an endpoint's models | S2.6 |
| `account.test` | Run a throw-away test task through the endpoint | S2.6 |
| `executor.models.available` | Models a runner can use | S2.6 |
| `executor.setup.candidates` | Candidate providers for the connect flow | S2.6 |
| `executor.setup.models` | Ranked models of one provider | S2.6 |
| `executor.setup.connect` | Hand back the `opencode auth login` command | S2.6 |
| `runner.add` | Declare a runner, its routing rule and pacing rank; optional check job | S2.7 |
| `runner.check` | Five-step check job | S2.7 |
| `plugin.list` | Installed plugins and built-in adapters, with state | S2.11 |
| `plugin.doctor` | Health report for plugins | S2.11 |
| `plugin.enable` / `plugin.disable` / `plugin.remove` | Grant, stop, remove | S2.11 |
| `plugin.settings.get` / `plugin.settings.set` | Read and write plugin settings | S2.11 |
| `plugin.install` | Retired refusal, kept until the next protocol major | S2.11 |
| `plugin.tool.list` / `plugin.tool.call` / `plugin.tool.allow` | Plugin tools for people, planners and executors | S2.14 |
| `plugin.command.run` | Run a plugin command | S2.14 |
| `plugin.ui.list` / `plugin.ui.render` / `plugin.ui.action` / `plugin.ui.visibility` | Plugin UI surfaces | S2.14 |

Related operations owned elsewhere that touch this area: `account.usage.check` and `runner.list/set/remove/settings.*/models.*` (S1), `agent.*` (S4), `host.*` (S5), `config.set` for a planner change (answers `unavailable` until S4.5 lands), `assistant.*` (S6).

Failure rule for every operation: a refusal uses the established `CoreError` code and a message that names the fix. Nothing is forwarded to TypeScript, and an operation never returns success for work it skipped.

## 4. Design

### 4.1 Compiled-in adapters

An adapter is host code behind a trait. It holds no plugin grants and needs none. It is reviewed under the SEC rules (SEC-1, SEC-2, SEC-5, SEC-6, SEC-7). It is constructed once at start and handed to the scheduler and operations as `Arc<dyn Trait>`.

| Trait | Compiled-in implementations | Piece |
|---|---|---|
| `UsageReader` | Claude files and Codex rollout logs (S1.5); Codex live rate limits, `arkcli` plan reader, metered `opencode stats` | S2.2 |
| `Classifier` | `rules` (S1.6); `ollama`; hosted (`jev`-style HTTP, key by env name) | S2.3 |
| `Notifier` | OS notification: `osascript` or `notify-send` | S2.4 |
| `EndpointAdapter` | Key store, state file, `opencode.json` render, launch env, discovery, test task | S2.1, S2.6 |
| `HostRunner` | SSH: probe, upload, stream, fetch, fixed remote scripts | S2.10 |
| `PlannerAdapter` | Trait only here; implementations in S4.4 | trait in S2.1 |
| `PolicyHook` | None. Policy is only ever provided by an outside plugin | S2.13 |

Rules for every adapter:

1. Argument vectors only, fixed timeouts, kill the process tree on cancel, no inherited `PACER_*` token variables. Children die with the service.
2. Secrets reach only the process that needs them (`PACER_KEY_<NAME>` to the agent). They never appear in argv, config, logs, events, job output or API results (SEC-2).
3. A failing adapter never fails the service. A usage read that fails is a stale reading with the reason; a notifier failure is reported and the event pump continues; a classifier failure falls back to `rules`.
4. Tests use stubs on `PATH` for `opencode`, `codex`, `claude`, `arkcli`, `ssh`, `security`, `osascript`, a temporary `HOME` and `PACER_HOME`, a loopback server, and the Fake service manager and Keychain stubs of S4.0 where relevant. They never read the maintainer's Keychain, `~/.claude`, `~/.codex` or `~/.ssh`.

### 4.2 The planner trait

S2 defines the interface; step 3 implements it for claude-code, codex, cursor and opencode. Signature intent (final names are the builder's):

```
trait PlannerAdapter {
    fn id(&self) -> PlannerId;
    fn detect(&self, env: &DetectEnv) -> Detection;          // binary, version, install hint; no writes
    fn plan(&self, input: &PlanInput) -> Vec<FileChange>;    // pure: create, update, restore, unchanged, kept
    fn check(&self, env: &CheckEnv) -> Vec<Finding>;         // are the managed files intact
}
```

The transaction engine, journal, snapshots and undo belong to S4.3, not to this trait. The trait lands as a small module with S2.1 so S4.3 can depend on it.

### 4.3 Outside plugins: the extension points kept (B1)

A plugin is a folder `$PACER_HOME/plugins/<id>/` with `pacer-plugin.json` and an executable entry. The host speaks JSON-RPC 2.0 over the child's stdin and stdout, as protocol 1.13.0 defines. The schema is not changed (no protocol major); unsupported points are refused at manifest load.

| Supported | Refused at load with "not supported in this build: <point>" |
|---|---|
| policy, observation/decision, classifier, usage, notifier, mcpTools, commands, UI surfaces and settings, workflow definitions, canvas check, agent skills, pairing | executor, hostRunner, remoteCaller, agentSession, planner, endpoint, assistant, diagnostic |

Workflow definitions and canvas checks from outside plugins stay (B21); steps 5 hooks consume them as typed calls only.

Capabilities kept for outside plugins: `fs.read`, `fs.write` (scope globs), `fs.tree`, `process.spawn` (pinned executables, denylisted environment), `net.http` (host scopes, `secretRef` bearer), `secrets.resolve`, `config.get`, `log`, `usage.state`. Capabilities removed: run, remote, worktree, orca, duplex, hosts, bundle. A manifest that requests a removed capability is refused at load with the same message form.

Lifecycle:

- Children start lazily on the first call and run only inside `pacer serve` (B2). States: idle, starting, ready, failing.
- Three crashes within 60 s make a plugin `failing`; restart backoff doubles from 1 s to 30 s; `plugin.enable` clears `failing` after the window.
- Each call is sealed by the host: grants, scopes, deadline, caller kind. On deadline the plugin gets `$/cancel` and the caller `plugin_timeout`.
- The child environment holds only `PATH`, `HOME`, `PACER_HOME`, `PACER_PLUGIN_ID` and the protocol version. Stderr goes to `logs/plugins/<id>.log`, capped at 1 MiB.
- On service stop children are stopped; if the service is killed they exit on stdin EOF.

Policy plugins (S2.13): `policy.before` runs at delegate, route and review. A veto stops the action with the reason and the plugin id. An amendment may only restrict; it can never choose the executor and review cannot amend. Closed mode fails closed: a granted policy plugin that is missing, cannot start, times out or fails vetoes, and a queued task holds `waiting_retry`. Open mode continues and status shows one warning naming the plugin. The unreadable-old-manifest case fails closed in closed mode.

### 4.4 `plugin.list` and built-in adapters (B3)

`plugin.list` returns installed plugins first, then one read-only row per compiled-in adapter with `builtin: true`, its kind (usage reader, classifier, notifier, endpoint, host runner) and its provider name. Built-in rows have no enable, disable or settings; operations that target one answer `not_allowed` ("built in; nothing to change"). Bundled plugin rows no longer exist.

### 4.5 The SDK and examples (B17)

`crates/plugin-sdk` and `packages/plugin-sdk` stay as the published SDKs for authors outside this repository. They are not dependencies of the service build, and first-party code stops using them. The `examples` plugins (two samples) move next to the SDK in S8.7 and are kept as documentation and test fixtures.

### 4.6 Endpoints and keys

- Key stores: `keychain` (macOS, via `/usr/bin/security`, key on stdin, never in argv), `file` (`$PACER_HOME/secrets/<name>.key`, 0600, dir 0700, atomic write), `env:<NAME>`. A key file with a wider mode is refused and the message names the fix. A missing Keychain item (exit 44) is "absent", not an error.
- The three places that read Keychain items today (`account-ops`, `status`, `machine-ops`) are consolidated into one store in the endpoint crate.
- `opencode/opencode.json` (0600) holds placeholders only; keys travel as `PACER_KEY_<NAME>` to the agent. Rendering is single-writer, last write wins, never torn.
- Discovery is `GET {base}/models` with the key as bearer, 10 s, no URL credentials. `http` is allowed only for loopback and private-range hosts; any other host needs `https` (B15). Status mapping: 401 or 403 `refused`, 404 `not_listed`, bad JSON `invalid_response`.
- The test task makes a temp git repo and runs `opencode run` for up to 120 s; success is the file `hello.txt` containing `ok`.
- The key is never in a response, log, journal or `decisions.jsonl`; `configuredSecrets` redaction covers `protocol.jsonl` and decision logs.

### 4.7 Accounts

- A Claude or Codex account is a 0700 home folder plus a strategy entry. Claude gets the passive status-line telemetry hook; if that setup fails the add still succeeds with a note.
- Writes are one validated strategy edit under the `accounts` lock; cached evidence and usage for a removed account are retired. The folder is created after validation and rolled back on failure, so a crash leaves no half account.
- `account.remove` refuses an account a runner uses (`conflict`). `delete_home` refuses a folder that is another account's home, a system path or a path outside the allowed roots, and deletes nothing in that case.
- `account.signin` opens the login in a terminal when S5 provides terminal open; otherwise it returns the headless command with the home variable quoted. After the terminal exits, usage is refreshed once and once again after a delay (no 40-step poll).
- Cursor, Grok and Agy accounts have no quota usage; they stay "use reactive".

## 5. On-disk state

All formats stay readable (P4); Rust writes them in the same shapes and does not need byte-equal output.

| Path under `$PACER_HOME` | Format | Writer after this step |
|---|---|---|
| strategy `plugins:`, `accounts:`, `runners:`, `classifier:` | YAML | Typed config (S1.2) |
| `plugin-settings.json`, `plugin-tools.json` | JSON | S2.11, S2.14 |
| `plugins/<id>/` | folder | the person |
| `logs/plugins/<id>.log` | text, 1 MiB cap | S2.11 |
| `endpoints/state.json`, `secrets/<name>.key`, `opencode/opencode.json` | JSON, key, JSON | S2.1 |
| `secrets` (file, 0600) | `NAME=value` lines (hosted-classifier key by env name) | the person; mode checked on read |
| `cache/models.json`, `cache/available-models/*` | JSON | S2.6 |
| `cache/arkcli-usage-plan.json`, `cache/codex-cursors.json`, metered cache | JSON | S2.2 |
| `state/runner-checks.json` | JSON | S2.7 |
| `state/policy-hmac.key` (0600, parent dir not group/other writable) | key | S2.13 |
| `decisions.jsonl` (+ `.1` at 10 MiB, 0600) | JSONL | S1.6 / S2.3 |

An old `run/host.sock` or `run/host.key` left from an earlier version is ignored or removed at start, without error.

## 6. Security and failure behaviour

- Spawn sites: `codex app-server` (10 s), `arkcli usage plan` (8 s, cached 10 min), `opencode stats` (15 s, cached 5 min), `opencode auth list`, `opencode models`, `opencode run`, `cursor-agent models`, `security`, `osascript`/`notify-send` (5 s), `ssh`, `claude`/`codex login`. Each is argv-only with a fixed timeout (SEC-5).
- SSH uses a BatchMode alias with `ConnectTimeout`; an alias that begins with `-` or does not match the target pattern is refused; remote scripts are fixed text; a fetched bundle is refused above 50 MB or 500 commits (SEC-6). No live remote test runs without the maintainer's approval.
- Outside plugins are arbitrary code run as the user; grants and sealed calls are the only containment (no sandbox). Review targets: `..` and symlink escape of read scopes, environment inheritance, redirect-following HTTP, stderr floods, bearer leakage.
- A call from an executor session keeps the work-grant checks; a run grant or assistant grant cannot call plugin tools.
- Data egress: the hosted classifier sends task text to a third party. It is marked `external`, is off by default, honours `log_state`, and bounds the request size.
- The keyless-classifier defect (closed PR #1192) cannot recur: first-party classifiers are in-process, and outside plugins are called in-process too. It stays as a regression scenario (S2.3 scenario 1, S2.11 scenario 1).
- Locks: strategy edits under `plugins`, `accounts`, `runners`; one service per home (S1.3 runtime lock).

## 7. Drop list

TypeScript behaviour deliberately not carried over. None removes a SEC-* or API-5 control.

| # | Dropped | User-visible effect |
|---|---|---|
| D1 | Core-to-owner bridge: `host.sock`, `host.key`, challenge, attach, relay | None. One process has nothing to bridge |
| D2 | Bun launch of bundled plugins (`pacer plugin run <id>`) | None |
| D3 | Executor, hostRunner, remoteCaller, agentSession, planner, endpoint, assistant plugin points and the run, remote, worktree, orca, duplex, hosts, bundle capabilities | An outside plugin using them is refused at load with a clear message |
| D4 | Orca panel, backend, `orca_account`, `usage_source: orca`, `pacer plugin install/update/status/uninstall` | `account.add` with `orca` refused: "orca not available in this build" |
| D5 | Sign-in usage poll every 15 s for 10 minutes | Usage refreshes once on terminal exit and once after a delay |
| D6 | Classifier shadow mode, bench, truth labels, metrics, `pacer bench` | No benchmark command. The `ollama` and hosted adapters and the decision log stay |
| D7 | Byte-exact JS output: quoted codec, Bun-glob and JS semantics | Existing files stay readable; new output may differ in whitespace |
| D8 | JavaScript prototype-name refusals (`constructor`, `toString`) as account names | Those names become valid if the name rule allows them |
| D9 | `PACER_FORWARD_OPS` and the `*_stays_forwarded` predicates | None |
| D10 | Manifest byte-equality tests and the plugin wrapper of the closed port | None |
| D11 | `plugin.install` retired refusal | Kept until the next protocol major, then dropped |
| D12 | Unlimited-host `net.http` scope for the endpoint adapter | Discovery URL is checked in code (B15) |
| D13 | `PACER_TEST_LOCAL_SERVER_PORTS` in the production path | Exists only under the `test-seams` feature |
| D14 | The old-manifest-may-be-policy fallback outside closed mode | Fail closed in closed mode only |

## 8. Pieces and acceptance

Sizes are agent-days (build plus review and fix). Tier is builder / reviewer: m = medium, L = largest. Every scenario runs through the real binary with `PACER_CORE=off` and the stubs of section 4.1. Source detail: the plugins inventory, section 6 (scenario wording adapted).

### S2.0 Spec, drop list, governance text (m / m, 1.5)
This document and ADR 0037. Acceptance: repository-rule review passes; no machine paths or personal data; the 30 operations here equal `op_slices.json`.

### S2.1 Endpoint store (m / L, 3.5)
New endpoint crate: keys, state, redaction list, `opencode.json` render under a single-writer lock, launch env; the `PlannerAdapter` trait module. Needs S1.2, S1.4.
1. Given an endpoint account with a file key, when a launch env is built, then `opencode.json` has the provider with a placeholder, mode 0600, and the key bytes appear in no file under `PACER_HOME` except `secrets/<name>.key`.
2. Given a Keychain key (stub `security`), when read, then argv never contains the key and exit 44 is "absent".
3. Given two concurrent account writes, when both render, then the file is never torn and the last write wins.
4. Given `runner.set` on an endpoint runner, when it completes, then `opencode.json` is re-rendered with no core-link warning.
5. Given a key file of mode 0644, when read, then the call refuses and names the fix.

### S2.2 Usage reader adapters (m / L, 2.5)
Codex live, `arkcli`, metered. Needs S1.5, S1.4.
1. Given a `codex` stub that answers `app-server` with two windows, when a refresh reads Codex, then the reading has the weekly and 5-hour windows with `source: provider-cli`.
2. Given the stub times out, when read, then the reading is stale with "timed out" and no child remains.
3. Given an `arkcli` stub that says `refresh_token`, when read, then availability is `unknown/authentication_failed` and the message says to sign in.
4. Given a metered account and an `opencode stats` stub with cost, when read, then `spendUsd` and a `7d $` window appear; with a missing cost and only a token budget, the tokens window is used.
5. Given read-only mode and a stale cache, when read, then no child is spawned.

### S2.3 Classifier adapters (m / m, 2.5)
`ollama` and hosted. Needs S1.6.
1. Given `classifier: default: ollama` and an unreachable URL, when `routing.route` runs, then it answers with `rules` and records `fallback: true`.
2. Given the hosted adapter without its env key, when asked, then it errors without sending a request and the decision falls back.
3. Given the hosted adapter is `external` and `shadow_external` is false, when deciding, then it is not called.
4. Given a response below `min_confidence`, when decided, then the answer is the `rules` one and the attempt is logged.
5. Given `log_state: none`, when a decision is logged, then `decisions.jsonl` has no task text.
6. Given a 100 KB state text, when sent, then the request is bounded (the cap is a constant chosen in the piece and tested).

### S2.4 OS notifier (m / m, 1)
Needs S1.13.
1. Given a fake `osascript`, when a notification is sent, then argv is `-e <script> <title> <body>` and a quote-laden title is passed as an argument, not in script text.
2. Given the command exits 1, when sent, then delivery is reported false and the event pump continues.
3. Given an unknown platform, when sent, then nothing is spawned.
4. Given a title over 256 or a body over 2048 characters, when sent, then both are truncated.

### S2.5 Account add, edit, remove, list (m / L, 3.5)
Needs S2.1, S1.5.
1. Given core-off, when `account.add` creates a Codex account at a new folder, then the folder is 0700, the strategy has the account, and `account.list` shows sign-in "no".
2. Given a Claude add whose telemetry setup fails, when added, then the add still succeeds.
3. Given an account used by a runner, when removed, then `conflict` and nothing changes; given `delete_home` on another account's home, then refused and nothing deleted.
4. Given `account.add` with `orca`, when called, then `not_allowed` with the Orca message.
5. Given an endpoint add with a key, when called, then the key lands in the chosen store, the response and logs hold no key, and `endpoints/state.json` is reset.
6. Given a crash between the strategy edit and the folder create, when restarted, then no half account remains.

### S2.6 Endpoint network operations and executor setup (m / L, 4)
Needs S2.1, S1.4.
1. Given a stub server returning `{data:[...]}`, when `account.models` runs, then models with context sizes return and the key is sent only as the Authorization header to that server.
2. Given 401, 404 and invalid JSON, when run, then `refused`, `not_listed` and `invalid_response` are returned.
3. Given a base URL `http://example.com` with a non-private host, when discovery runs, then it is refused without a request; with `http://127.0.0.1:<port>` it proceeds (B15).
4. Given a test task where the stub `opencode` writes `hello.txt` with `ok`, when `account.test` runs, then state `ready`; with other content, `not_working` and the reason, with no key in the text.
5. Given the catalog host is unreachable and a stale cache exists, when candidates are listed, then the stale list is used.
6. Given no local server on port 11434, when candidates are listed, then the local group is absent with no delay beyond the probe timeout.
7. Given no cache and an OpenCode runner, when `executor.models.available` runs, then the stub `opencode models` runs with the denylisted environment and the answer is cached 10 minutes.
8. Given the request is cancelled during a test task, then no `opencode` child and no temp repo remain.

### S2.7 `runner.add`, `runner.check` (m / m, 2.5)
Needs S2.6, S1.5 (jobs), S1.J.
1. Given a stub `codex` and a signed-in account, when `runner.add` runs with `test:true`, then the response carries a job id and the job passes five steps.
2. Given a missing CLI, when checked, then step 1 fails with "CLI not found" and later steps do not run.
3. Given an unknown runner, when `runner.check` runs, then `unknown_executor`.
4. Given the service restarts mid-job, when it returns, then the job shows as interrupted, not running.
5. Given Orca flags, when `runner.add` runs, then refused.

### S2.8 `account.signin` (m / m, 1)
Needs S2.5; S5 terminal open (soft).
1. Given a Claude account, when run headless, then the response is the command with the home variable quoted for the shell.
2. Given an unknown account, then `invalid_input`; an endpoint account, `not_allowed`.
3. Given the terminal exits, when usage refreshes, then `account.list` shows the new sign-in state within one refresh.

### S2.10 SSH host runner and remote caller (L / L, 6.5)
Needs S1.3, S1.4, S1.6. Remote caller folds into the runner.
1. Given an `ssh` stub, when `check` runs, then argv has `-o BatchMode=yes -o ConnectTimeout=...`, the alias passes the target pattern, and nothing from the repo path reaches a shell unquoted.
2. Given an alias like `-oProxyCommand=x`, when used, then refused.
3. Given exit code 255, when checked, then "connection failed", not a crash.
4. Given a bundle over 50 MB or 500 commits, when fetched, then refused.
5. Given the stream child dies, when the session reads, then EOF is reported and the control path is cleaned.
6. No live remote test runs without maintainer approval.

### S2.11 Outside-plugin registry and lifecycle (L / L, 7)
New registry crate; trims `plugin-runtime` and `plugin-ops`. Needs S1.2, S1.3, S1.4.
1. Given a stub plugin that answers hello, when enabled with a grant, then `plugin.list` shows `ready` after a call and the child environment holds only the five allowed variables.
2. Given a stub that exits on its first call three times within a minute, when called, then state is `failing`, the next call is refused with the reason, and `plugin.enable` can restart it after the window.
3. Given a hello with another id or protocol major, when started, then refused and not left running.
4. Given the service is killed with SIGKILL, when checked, then no plugin child survives.
5. Given a call over its deadline, then the plugin receives `$/cancel` and the caller gets `plugin_timeout`.
6. Given no service, when `plugin.list` runs, then it reads manifests from disk and reports "not running" without error.
7. Given a plugin that writes 5 MB to stderr, then its log is capped at 1 MiB.
8. Given a manifest that declares an `executor` point, when loaded, then refused with the unsupported-point message.
9. Given built-in adapters, when `plugin.list` runs, then they appear read-only with kind and `builtin: true` (B3).

### S2.12 Capability brokers (L / L, 5.5)
Needs S2.11.
1. Given `fs.read` of `${PACER_HOME}/cache/*.json`, when the plugin reads `../secrets/k.key`, then denied.
2. Given `process.spawn` scoped to `git`, when the plugin asks for `sh -c ...`, then denied; the child gets no `PACER_*` token variables.
3. Given `net.http` scoped to one host, when a redirect leaves it, then refused; the `secretRef` bearer is never returned to the plugin.
4. Given a call is cancelled while a child runs, then the tree is killed before the call returns.
5. Given no grant, when a plugin calls a capability, then `capability_denied` and an activity record.
6. Given a symlink inside a read scope pointing outside it, when read, then denied.

### S2.13 Policy plugins (L / L, 4.5)
Needs S2.11, S2.12, S1.8.
1. Given closed mode and an installed policy plugin that cannot start, when `task.delegate` runs, then `unavailable`, and a queued task holds `waiting_retry`.
2. Given open mode and the same plugin, when delegating, then the task is created and status shows one warning naming the plugin.
3. Given a policy that vetoes with a reason, then `not_allowed` with that reason and the plugin id.
4. Given a policy that amends the executor, then the amendment is refused and the decision fails in closed mode.
5. Given the plugin lacks `tasks.read`, then goal and repo are withheld (empty goal, opaque repo key).
6. Given the context changes between decision and commit, then `conflict`.
7. Given `policy-hmac.key` in a directory of mode 0755, then refused.

### S2.14 Tools, commands, UI surfaces (m / L, 3.5)
Needs S2.11, S2.12.
1. Given a tool plugin, when a planner calls a tool not opted in, then `not_allowed`; after `plugin.tool.allow` by the person in a terminal, it works.
2. Given an executor session with a work grant, when it lists tools, then the caller kind is `executor` with its task folder.
3. Given a run grant or assistant grant, when it calls a tool, then refused.
4. Given a UI action with a stale epoch, then `conflict`.
5. Given the plugin is killed during a call, then `plugin_unavailable` naming the plugin.

### S2.15 Exit (m / L, 2.5)
Delete the plugin bridge (`/_internal/plugins`, `host.sock`, attach modules, `PACER_NATIVE_PLUGIN_HOST`), the core owner client, and every bundled plugin without a remaining user (the agent-session plugin stays until S5.8, the assistant-executor plugin until S6.A4, the dev workflows data plugin until S6.W1). Record, do not delete, the rest of `src/plugins/` that other areas still import. Run live validation (rule CT-11).
1. Given a service with default settings and a policy plugin enabled, when `ps` is inspected, then there is no `bun` and no `pacer-core` process.
2. Given a search of `crates` and `src` for `_internal/plugins`, `PACER_HOST_SOCKET`, `PACER_NATIVE_PLUGIN_HOST`, then no hits outside the retired-flag note.
3. Given the 30 operations, when the per-area gate runs, then selective, forwarded and exec-Core counts are zero.
4. Given an old `run/host.sock`, when the service starts, then it is removed or ignored without error.

## 9. Governance

Section 4.1 compiles in three adapter kinds that amendment 0.30.0 A2 does not name: endpoints, planners and the SSH host runner. [ADR 0037](../decisions/0037-first-party-adapters-widened.md) proposes the widening (amendment 0.31.0). It is a proposal. Neither this spec nor the ADR is adopted until the maintainer merges it, and S2.1, S2.10 and S4.4 must not merge code that compiles those kinds in before it is.

## 10. Not verified

- How much of the closed port (#1315) lifts cleanly behind the traits; only two of its modules were read.
- Whether S1.9b already renders `opencode.json` and the key environment. S2.1 is scheduled early to cover it.
- The live shape of `account.list` rows the app relies on beyond what the ledger states.
- `runner.check` behaviour across a restart depends on the S1.5 jobs registry.
