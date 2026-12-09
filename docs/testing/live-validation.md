# Live validation

CT-11 requires live evidence for runtime behavior changes. Use the checkout under review with a sandbox service, then exercise every affected surface. Unit tests support this check; a passing test suite alone does not establish live behavior. Docs-only, test-only and CI-only changes are exempt.

OTA event traces remain in the report's evidence details. They do not assert a
behavior verdict; the driver's outcome checks provide that verdict. Required
behavior notes without a verdict still count as UNVERIFIED.

## Native operation routing

Release builds include the native operations listed in the M2 ledger. In development and
future native-enabled builds, `PACER_FORWARD_OPS` is a comma-separated list of
operation names, or `*`, that forces native operations back through the TypeScript
core. It cannot enable an operation. The setting is read at startup and logged once
to stderr. `/v2` always forwards; stdio dispatches natively only after an accepted
protocol 3 `hello`. Work-grant requests remain forwarded to the core for scoped
authorization, and a stdio session holding a work grant, an enforcement or
assistant identity, a run grant or the orchestrator role runs no operation
natively. For a diagnostic run, `PACER_DEBUG_NATIVE=1` writes `native <op> <id>`
to stderr for stdio requests with an ID, and `native <op>` for HTTP requests
and notifications, when the Rust handler executes. The test-only `test-ops` build exposes
`test.echo` and `_debug.native` for strict native evidence; release builds do not.
With a `test-ops` front door and an uncompiled core, `PACER_TEST_LOCAL_SERVER_PORTS=<ollama>,<lmstudio>`
moves the `executor.setup.candidates` probes off the fixed ports 11434 and 1234 to
loopback fixture ports; see the harness safeguards below.

## Start and inspect a sandbox

From the checkout root:

```sh
bun run live up --id my-change
bun run live status --id my-change
bun run live pacer --id my-change -- status --json
bun run live login --id my-change
```

`up` creates `.work/live/my-change/` with a private pacer `home/`, a guarded `bin/pacer`, a disposable git `repo/` with an initial commit, logs and evidence. `--repo-template <dir>` copies a starting project, excluding `.git`, `.work` and `node_modules`, and creates a fresh git history. It never uses the template itself as the executor's working directory. IDs contain letters, digits, underscores or hyphens. Omitting `--id` selects the most recently created sandbox. An existing ID is never overwritten.

For UI inspection, opt in to synthetic sample data before the service launches:

```sh
bun run live up --id ui-check --seed ui
bun run live login --id ui-check
```

`--seed ui` completes the derived setup checklist and supplies five sample tasks: waiting for review, failed with a removed worktree, partial, running, and accepted/done. The running task is a work-tree root with two subtasks, one accepted with 11,963 measured Codex tokens and one still running, so the Tasks tree shows a live token total without an executor. It also supplies task attention entries and quota readings for two accounts, reusing the UI fixtures in `test/fixtures/ui/`. The home (`#/`), review (`#/review`), sessions (`#/sessions`) and task detail routes can then display sample work. Unknown seed names are rejected before a sandbox is created; `--seed` is valid only for `up`.

`--seed plugin-remove` includes the UI sample data and one inert installed plugin,
`fx-live-remove`. It is solely for one `plugin.remove` request through the guarded
public proxy. The proxy permits only `/v3`, a strict JSON body naming that ID,
the sandbox app Origin/client headers, the recorded live service incarnation, and
the exact private fixture tree under this checkout's `.work/live/<id>/home/plugins/`.
It refuses changed content, extra files, symlinks, hardlinks, foreign ownership or
permissions in the plugin, `strategy.yaml` and `home/orca/` lock paths, a held
`plugins` or `plugin-settings` lock, and all other plugin IDs. An atomic claim file consumes permission
before forwarding, so a failed or uncertain request cannot be retried; start a
new sandbox for another attempt. The service still checks its normal session
authentication. The ordinary D8 refusal below remains in force for every other
`plugin.remove` request. After removal, confirm the response, absent folder and
absent plugin list entry, then record the result in the live report. The
`updater`, `repair` and Codex integration repair fixtures, and shells without a
folder, still require `--seed ui`.

All seed files are written under the sandbox's `home/`. In this mode only, `HOME` and tool config directories also point there. Synthetic account logs and empty login markers replace native account state. Status-only `launchctl`/`systemctl` stubs satisfy the setup check and refuse mutations; executor stubs refuse execution, so new work submitted there (`delegate`, `dispatch submit`) stays queued, waiting to retry its version check. These represent fixture readiness, not an installed service or authenticated accounts. The running tasks have no executor process, child PID or resumable run; PID 1 is used only as a liveness sentinel, never as a signal target. Use an unseeded sandbox for real executor validation. D3 and D8 still apply.

The service and D8 guard proxy run detached from this checkout on two different free loopback ports, neither 4317. `session.json` records the public `port`, private `innerPort`, service `pid` and `proxyPid`. All clients use the public port (`PACER_PORT`); only the service binds `innerPort` via `--port`. Startup verifies the proxy identity, inner service identity and forwarded `/health`. Inspect `logs/serve.log` and `logs/proxy.log` if startup fails. `bun run live status` lists all sandboxes, including stopped ones retained with `--keep`.

### Machine identity and the Keychain

On macOS the machine identity keeps its private key and install salt in the login Keychain (see [Machine identity](../machine-identity.md)), and `pacer serve` creates them at startup. By default `up` therefore puts a `security` stub first on the sandbox `PATH` (`bin/security`). The stub keeps generic passwords as files under the sandbox's `keychain/` directory, so a sandbox writes nothing to the login Keychain. The conformance runner uses the same stub.

To exercise the real Keychain, opt in when the sandbox is created:

```sh
bun run live up --id my-change --real-keychain
```

`session.json` then records `realKeychain: true`. `down`, with or without `--keep`, deletes the `machine-identity/<homeTag>`, `machine-identity-staging/<homeTag>` and `machine-install-salt/<homeTag>` items of the sandbox `home/` and of every copied home directly under the sandbox root that has `identity/machine.json` (for example a `home-copy/` made to test copied homes). It refuses before deleting anything if a home has the tag of your real `~/.pacer`, and it records the deleted accounts in the evidence log. Remove Keychain items of homes created elsewhere yourself. `--real-keychain` is valid only for `up`.

**Live Claude Code assistant checks.** Ask-mode self-test and Ask pacer turns that need the signed-in Claude Code subscription (control-protocol tools over the real CLI) must use `--real-keychain` so the sandbox can reach the account's Keychain items. Record the self-test and each tool-calling turn in the evidence report; tear down with `bun run live down` so sandbox Keychain items are removed.

### SSH and the fake host

Every sandbox also puts a fake `ssh` first on its `PATH` (`bin/ssh`). It wraps `test/fixtures/bin/ssh`, which runs the remote program locally with `HOME` set to the sandbox's `fake-host/home/` and logs each call to `fake-host/ssh.log`. The SSH alias `pacer-live-down.invalid` is refused as an unreachable host would be. In sandboxes started by `live up`, every `ssh` call made by the service, the guarded CLI (`live pacer`) and their plugin children reaches this fake. The upgrade, OTA and integrations fixtures start their own services without it; the integrations fixture runs its service and CLI with the caller's `PATH`, not the sandbox `bin/`. None of them declares hosts, so they make no `ssh` calls. There is no option to use the real SSH client: live tests against a real remote still need separate maintainer approval under SEC-6 and are outside this harness. Use `.invalid` aliases (`pacer-live-fake.invalid`) for sandbox hosts, so a real client could not resolve them either. Because the fake runs pacer's fixed remote scripts on this machine, keep every repository and account path in a sandbox host declaration under `~/`, which the fake resolves inside `fake-host/home/`; an absolute path would be used as a local path. For the same reason, D3 refuses the CLI forms of the host operations D8 refuses (`host add`, `host account add`, `host repo map`, `host repo setup`, `host setup`, `host clean` and `host terminal`), admits `host repo` only with the read-only `list` and `check` subcommands, and fixtures write their fixed host declarations into the sandbox `home/strategy.yaml` themselves. Because the sandbox `PACER_HOME` is long, pacer keeps its ssh control sockets in `/tmp/pacer-ssh-<uid>-<hash>`; `live down` removes only that sandbox's directory, derived exactly as pacer derives it.

### M1 runtime and artifact layout

To validate the development Rust front door, add `--front-door rust` to `up`. The harness builds `target/debug/pacer` and uses it for the service and guarded CLI calls, with `PACER_CORE_ARGV` pointing at this checkout's `src/cli.ts` through Bun. The recorded service PID is Root, bound to `innerPort`; its supervised `serve --internal` core uses another private ephemeral HTTP port. The D8 proxy remains the public sandbox endpoint. Both processes write to `logs/serve.log`. This development mode does not prove compiled sibling resolution, release packaging or signed native authority. Bundled plugin children retain the configured front-door or wrapper route; the source host supplies a fixed selector for its own Bun runtime and CLI module. Installed plugins do not receive that selector.

For native operation routing evidence, add `--native-test-ops` with `--front-door rust`.
The harness builds the test-only native operations into the sandbox front door and
records this choice in `session.json`; release builds do not include these operations.
Use the guarded public proxy for HTTP checks. To check the forward override in
a separate sandbox, add `--native-forward-echo`; it fixes
`PACER_FORWARD_OPS=test.echo` for that sandbox. Record the native trace from
`logs/serve.log` and the forwarding result as behavior notes in each report.
Four more `up` options also need `--native-test-ops`. `--local-model-ports <ollama>,<lmstudio>`
points local model probes at two distinct harness-owned loopback fixtures (`PACER_TEST_LOCAL_SERVER_PORTS`). The harness refuses 4317 and the probe defaults 11434 and 1234, binds both requested ports before starting the service, and refuses startup if either is already bound. By default the fixtures close connections. Choose `--local-model-fixture ollama=ok,lmstudio=fail:100` to serve a fixed two-model list on the first port and delay failure by 100 ms on the second; each mode is `ok`, `fail`, or `fail:<milliseconds>` (0–9999). The fixture serves `/v1/models` and `/api/tags` locally and never forwards requests. Fixtures are stopped with the session; use only while the fixture process remains alive. On macOS the service and its Core child also run under a sandbox denying outbound TCP to ports 4317, 11434 and 1234; `session.json` records `modelProbeSandbox`. This does not sandbox unrelated network traffic or protect against a fixture process dying and its port being reused. `--core-fixture <file>` runs a test Core entry
from `test/fixtures/` instead of `src/cli.ts`; the entry reads its own fixture variables
from the environment of `up` (for example `DISCOVER_PLAN` for `core-discover-plan.ts`).
`--native-forward-ops <ops>` sets `PACER_FORWARD_OPS` so a second sandbox can compare
forced forwarding for those operations. `session.json` records each choice.
The D3 guard refuses generic stdio calls. For a native test-ops sandbox without
`--native-forward-echo`, run `bun run live native-stdio --id <id>`. This fixed
fixture starts the sandbox's Rust front door with the sandbox home and Keychain
stub. The native test binary is pinned inside the sandbox at `up`, so later Cargo
builds cannot change the exercised bytes. The fixture sends protocol-3 `hello`,
`test.echo`, then protocol-2 `hello`, and records
the exact replies and native execution trace. It then sends fixed v3/v2 `hello`
requests with `PACER_FORWARD_OPS=*` and checks both replies without a native trace.
It accepts no operation, path or
environment override. The normal guarded `live pacer -- api --stdio` remains
refused. Report native stdio as PASS only when this fixture passes.

Stdio plugin operations have their own fixed fixture, `bun run live native-plugin-stdio
--id <id>`, for any Rust front-door sandbox without forwarding or the real Keychain; it
does not need `--native-test-ops`. It installs the conformance `fx-ui` plugin in the
sandbox home if missing, then opens two stdio connections, with
`PACER_NATIVE_PLUGIN_HOST=0` and `=1`. Each sends `plugin.list` before `hello`, which
must reach TypeScript, then `hello` (protocol 3), `plugin.list`, `plugin.enable`,
`plugin.doctor`, `plugin.ui.render`, `plugin.settings.get`, `plugin.disable`,
`plugin.enable` and `plugin.doctor`. Every protocol-3 plugin request needs exactly one
native trace, and the flag-on connection must print its owner decision
([ADR 0027](../decisions/0027-one-native-plugin-owner-per-home.md)). On a sandbox started
with `--native-plugin-host` the flag-on connection must attach to the service's
`run/host.sock`, and the service's `plugin.doctor` must report the same plugin process.
Otherwise it must own its children on `run/s<12-hex>.sock`, or, when the sandbox home is so
deep that this path exceeds 103 bytes, in the private per-user `pacer-<hash>/` directory
([ADR 0027](../decisions/0027-one-native-plugin-owner-per-home.md)); both the socket and the
plugin process must be gone after the connection ends. On a running sandbox the fixture
then checks `plugin.list` and `plugin.doctor` over HTTP. Run it again after
`live down --keep` for a home without a service. `--stop-service` (only with
`--native-plugin-host`) runs only the attached connection, keeps it open, stops the sandbox as
`live down --keep` does, and requires `plugin_unavailable` with a restart hint from the next
render. A sandbox started with `--native-plugin-host` binds `run/host.sock`, whose path must
fit in 103 bytes, so run attach checks from a checkout with a short path.

The service's own plugin lifecycle has a fixed fixture, `bun run live native-plugin-owner
--id <id>`, for a healthy `--front-door rust --native-plugin-host` sandbox. Over the guarded
proxy it requires one SSE `config` event for the plugins area after each of `plugin.enable`,
`plugin.disable` and `plugin.enable`. It then kills the service's `fx-ui` process three times:
the `plugin.list` states must follow the TypeScript registry (`ready`, `idle` with the exit
reason, `ready`, and `failing` after the third crash), the restarts must wait out the 1 and
2 second backoff, and `plugin.enable` must restart the plugin at once. A second
`pacer serve` on the same home and another port must exit 3 after its bounded wait and name
the owner's pid, and `pacer doctor` must report the live socket with that pid. The restart
cycle then starts a serve that waits for the owner, stops the service and waits for its whole
process group to exit, checks that the waiting serve took over `run/host.sock`, stops it, and
starts the service again on its port. Last, it holds a `plugin.ui.render` and, 1 second into
the call's 2 second deadline, sends SIGTERM to the service pid alone (the plugin child shares
its process group): the service and its plugin process must exit within the 2 second grace plus 1.5
seconds, leaving no socket, sidecar or plugin process, and the service starts again.

Validate compiled paired artifacts separately with the fixed repair/pair and native OTA modes below. A signed paired native app retains Root as the public native listener owner and transfers a duplicate to its verified core; the core accepts peers with their genuine kernel audit metadata. Logical service evidence names Root and records the actual core separately. Record the exact source fingerprint, both binary hashes/versions, signing scope, exercised surfaces and every FAIL/UNVERIFIED case. Keep complete app bundles intact; never repair one executable inside a signed app.

Paired startup sends the listener and helper channel together in one descriptor-transfer frame. Root retains the helper channel’s sender duplicate until Core receives both descriptors, repeats the existing trust checks and acknowledges receipt. The bounded acknowledgement does not establish application readiness. Failure or generation retirement closes the pending channels; after acknowledgement, Root releases the duplicate so genuine Core EOF remains observable.

Root also directly parents the original immutable recovery helper. Its private helper-control channel accepts only bounded fixed helper requests, with role, hash, manifest/journal and static/dynamic image verification; it is not an API or environment selector. Root writes the existing bootstrap and invokes fixed `--ota-pipe`; paired mode never falls back to Core spawning an old helper. Evidence must show the old helper's unchanged bytes and actual Root parent, alongside original desktop/helper kernel audit identity.

Root retains the helper's three transferred I/O/control descriptors until Core
validates them and acknowledges receipt within the existing request deadline.
Any positive transfer may already have handed over authority: the independent
helper reaper and capacity permit survive receipt failure, timeout or cancellation.

Handed helpers may hold durable recovery authorization and must survive control EOF, Core restart and Root service retirement. Pre-handoff failures terminate/reap; explicit abort uses SIGTERM to the owned child. The four-helper limit belongs to Root across core generations and is released only when each actual helper exits. Do not infer public update completion from a committed native journal: require fresh outcome/readiness and cleanup proof. Bounded asynchronous channel deadlines do not strictly preempt synchronous filesystem/signature validation.

For `serve --port 0`, original argv retains literal zero while evidence records the actual nonzero bound port. Registration and native listener checks use the actual port and exact recorded launch identity. Do not rewrite evidence argv or bypass public guards.

For unseeded sandboxes, `HOME` stays unchanged so installed executors keep their authentication and usage readers see actual usage. The harness never reads or copies native tool credentials. `PACER_HOME`, `PACER_PORT`, `PACER_BIN`, `PACER_BACKEND=direct`, `PACER_NO_UPDATE_CHECK=1` and `PACER_ORCA_USER_DATA` select sandbox state. The sandbox drops every other inherited `PACER_*` value, so an outer pacer session's role, task ID, work grant and tokens never reach it. Only display and diagnostic settings pass through: `PACER_THEME`, `PACER_COLOR`, `PACER_ASCII`, `PACER_PLAIN`, `PACER_NO_ANIM`, `PACER_LOGIN_ENV` and `PACER_TRACE_STATUS`. `PACER_ASSISTANT_PACER_BIN` also passes through, so a sandbox can run a locally built `pacer-assistant-pacer` (the source-mode service never searches other directories for it). `PACER` itself (for example `PACER=off`) is kept. A minimal sandbox strategy initially routes to Codex; edit only the sandbox's `home/strategy.yaml` when testing other installed executors.

`PACER_LOGIN_ENV` defaults to `off`, so the login shell profile does not reorder an executor's `PATH`; an inherited value still wins. An unseeded sandbox still keeps the caller's `PATH` behind the sandbox `bin/`, so a real agent CLI that nothing in `bin/` shadows still resolves and can spend quota.

Processes the sandbox itself launches (executors, the certification canary, orchestrator turns and planner resumes) keep their identity when they call the guarded `pacer`. The guard recognizes them by the `PACER_LIVE_SANDBOX` mark naming this sandbox together with a `PACER_HOME` that resolves to its `home/`, and then keeps `PACER_ROLE`, `PACER_TASK_ID`, `PACER_WORK_GRANT`, `PACER_RUN_GRANT`, `PACER_RUN_ID`, `PACER_TURN_ID`, `PACER_ENFORCEMENT_MODE`, `PACER_ENFORCEMENT_TOKEN`, `PACER_REPORT_TOKEN`, `PACER_PLANNER_SESSION` and `PACER_CALLER_RESUME`. `PACER_RUN_DIR`, `PACER_TRANSCRIPT_REPORT` and `PACER_GUARD_FAILURE_MARKER` are kept only when they resolve inside that home, and `PACER_CANARY_MARKER` only when it names a probe's canary marker under the temporary directory the sandbox was started with. Paths with a `..` segment are never accepted. `env.sh` does not export the mark, so a shell that sources it carries no identity into the sandbox.

The guarded `pacer` runs in the caller's directory when its real path is inside the sandbox `home/` (which holds the task worktrees) or `repo/`, so relative paths resolve as the caller wrote them. From any other directory it runs in `repo/`. `GIT_CEILING_DIRECTORIES` stops git from searching above the sandbox. The guard and the CLI it starts do not load `.env` files or `bunfig.toml` from that directory. `mcp --assistant` accepts a turn's `PACER_HOME` only inside the sandbox `home/`.

**Never run live work against the user's checkout or real `~/.pacer`.** Use the disposable `repo/` for delegations. Never copy the user's pacer strategy, account homes or credentials into evidence. Real executors spend real subscription or paid budget. The harness does not start an executor until you request a delegation.

Use `live pacer -- ...` for commands: it sets the working directory to the disposable repo, records output and propagates the exit code. For tools that need exports, `bun run live env --id my-change` prints shell-safe exports (also saved in `env.sh`):

```sh
eval "$(bun run live env --id my-change)"
```

Use those exports in a dedicated shell so later work does not inherit the sandbox. The guarded `pacer` stays first on `PATH`, and `PACER_BIN` points at it. Each guarded call reapplies sandbox env, including calls made by child tools. Do not bypass the wrapper or override the sandbox coordinates.

The sandbox inherits the outer environment, including an agent harness marker (`AI_AGENT`, `CURSOR_AGENT`, `OPENCODE`, `CLAUDECODE`). With one set, pacer treats the terminal as an agent's, so the steps that are the person's (`canvas build`, `canvas board set --status approved`, `--override-findings`) are refused even from a pty, exactly as the product intends. To exercise them as the person, run from a terminal the person owns, or clear the markers for that call: `env -u AI_AGENT -u CURSOR_AGENT -u OPENCODE -u CLAUDECODE bun run live pacer --id my-change -- canvas build <id> <board>`. Report the markers you left set as UNVERIFIED for those steps.

The D3 guard exits **3** with a named rule for `install`, `uninstall`, `init`, `setup`, `statusline`, `update`, `service install|uninstall`, `plugin uninstall|remove`, `account add|rm|login`, `host add|setup|clean|terminal`, `host account add`, every `host repo` form except `list` and `check` (found after flags too), `orca`, `open` without `--print`, and `config set planner` in any spelling (`planner=…`, a different case, flags or `--` separators): the CLI calls `config.set` in-process with `integrations: "install"`, so D8 never sees it, and an unseeded sandbox does not redirect `HOME`, `CODEX_HOME` or `CLAUDE_CONFIG_DIR`. Shadow `launchctl` and `systemctl` binaries also refuse service-manager access. This is an operational guard for cooperative validation, not a security boundary for arbitrary executor code. D8 below guards network API operations. Keep tests within the stated sandbox scope.

## D8: service operation guard

Every network client (CLI/API, web/tray, TUI and desktop) uses the public proxy port. Do not call `innerPort` directly. The proxy forwards `/app/` assets, cookies and Set-Cookie, SSE chunks and session WebSocket text/binary frames. It rewrites Host to the inner loopback authority and rewrites Origin only when it matches the public loopback origin; foreign and missing Origins remain unchanged for normal upstream rejection. Authentication and `X-Pacer-Client: app` checks still apply. Refused WebSocket handshakes preserve upstream HTTP status, headers and bounded response bodies. Oversized, truncated, timed-out or chunk-framed refusals return 502; Bun exposes raw chunk framing on rejected upgrades, so the harness does not relay those bodies.

Refused operations return HTTP **403** with the protocol error shape `{ "error": { "code": "forbidden", "message": "Live validation D8: <op> changes the real user environment" } }`. Every refusal appends a note to `evidence/log.jsonl`, visible in the report as UNVERIFIED. No request bodies, keys or cookies are recorded in those notes.

Refused buttons are expected, including Setup's **Connect** button. Record the UI path and refusal; mark the requested live side effects **UNVERIFIED**. A visible refusal can verify the guard, but cannot verify the installation, login, update or terminal action it prevented. Do not bypass the proxy to make that button succeed.

The policy source of truth is exported as `BLOCKED_OPS` from `scripts/live/proxy.ts`. The table is checked against that constant by `test/live-harness.test.ts`. Handler audit: `src/api/ops.ts` (both `/v2/ops/` and `/v3/ops/` dispatch there), plus `src/api/ops-session.ts` for attachment:

<!-- D8 policy -->
| Operation | Handler audit and reason for refusal |
| --- | --- |
| `agent.connect` | setup.agentConnect installs integrations in real agent homes |
| `service.install` | setup.serviceInstall registers a real launchd/systemd login service |
| `agent.disconnect` | setup.agentDisconnect reverts integrations in real agent homes |
| `agent.undo` | setup.agentUndo restores/removes integration files in real agent homes |
| `account.signin` | accounts.signin / interactiveTerminal opens real terminals and login flows |
| `account.add` | accounts.add creates account homes; endpoints.addEndpoint may write Keychain keys |
| `account.remove` | accounts.remove may delete account homes and endpoint keys |
| `account.adopt` | endpoints.adoptEndpoint stores keys and regenerates provider config |
| `account.edit` | endpoints.editEndpoint stores keys and regenerates provider config |
| `host.add` | hosts.add enables remote execution outside the sandbox |
| `host.account.add` | hosts.addAccount maps real remote account homes |
| `host.repo.map` | hosts.mapRepo maps checkouts outside the sandbox |
| `host.repo.setup` | hosts.setupJob clones and changes remote repository identity |
| `host.terminal` | hosts.terminal opens a real SSH terminal |
| `update.apply` | applyUpdate may replace the installed binary and refresh integrations |
| `strategy.build` | buildStrategy opens a planning terminal in Orca, tmux or the OS |
| `config.set` | config.set can install and uninstall planner integrations; only a known key other than planner, or planner with integrations "skip", passes (CONDITIONAL_OPS) |
| `runner.add` | interactiveTerminal opens a real terminal (whole op refused conservatively) |
| `task.attach` | openSession can switch/create Orca terminals or split real tmux (whole op refused conservatively) |
| `host.clean` | hosts.cleanJob removes worktrees on remote hosts (whole op refused conservatively) |
| `desktop.update.*` | all desktop update operations except status require a verified OTA fixture |
| `plugin.remove` | plugins.remove deletes a plugin folder under the home (whole op refused conservatively) |
| `service.*` | all service operations except service.status can change the real login service |
<!-- /D8 policy -->

A row can pass conditionally only through `CONDITIONAL_OPS` in the same file, which inspects the request body. `config.set` is the only conditional row: the proxy reads at most 256 KiB of UTF-8 JSON and forwards the request only when `key` is exactly one of the `CONFIG_KEYS` and is not `planner`, or is `planner` with `integrations` exactly `"skip"`. Duplicate JSON fields resolve as in the service (the last one wins). A planner change with `integrations: "install"` or without `integrations`, an unknown or differently spelled key, and a malformed, oversized or non-UTF-8 body are refused with the same 403 response and evidence note. The command bar's `config-set` always sends `install`, so a planner change from the command bar stays refused. D3 applies the same body rule to a single inline `pacer api call config.set --params '<json>'`; `--params-file` and repeated `--params` stay refused because the guard cannot inspect them. Other `pacer config set` keys run in-process against the sandbox `strategy.yaml`; `pacer config set planner` is refused by D3 (see above).

`BLOCKED_OPS` matches exact operation names, so the proxy forwards a `/v2/ops/` or `/v3/ops/` request only when its path is exactly `/v2/ops/<name>` or `/v3/ops/<name>` and `<name>` is a registered operation (`OPS` in `src/api/ops.ts`, plus `test.echo` and `_debug.native` from `--native-test-ops` builds). A trailing slash, percent-encoding, a different case or an unknown name gets the same 403 shape with the message `Live validation D8: only exact registered operation paths are forwarded` and an evidence note. Bun already collapses repeated leading slashes before the proxy sees the path and forwards the normalized path, so `//v3/ops/<name>` is checked as `/v3/ops/<name>`.

`setup.init` is **allowed**: `setup.init` in `src/core/setup.ts` creates only `PACER_HOME/strategy.yaml`, or calls `config.set` with `integrations: "skip"`. Detection reads installed tools; it does not install integrations. Endpoint provider config regeneration itself is under `PACER_HOME/opencode`; account edit/adopt remain refused because their key paths can use the real Keychain. `host.add`, account mapping and repo mapping are conservatively refused even though their immediate config edits are sandbox-local: they enable later work on real hosts. Read-only operations and sandbox state changes remain available. Legacy delegation remains cooperative; new managed work requires strict native child control. Use only the disposable repository and do not register outside repos or add remote runners. This filter is not isolation for arbitrary executor code.

`terminal.list`, `terminal.rename` and `terminal.close` are allowed in the sandbox. `terminal.create` is allowed only for a shell whose canonical working folder is inside the disposable `repo/` or `home/` (a shell with no folder defaults to the service home, which is `home/` only in a `--seed ui` sandbox, so only there is the folder optional); other folders and app actions that launch external login, planning or SSH processes remain refused. Validate a harmless shell command in the disposable repository through the public proxy, then close the tab. Do not bypass D8 to exercise refused actions.

### Seeded Diagnostics repair

A `--seed ui` sandbox permits one additional operation: `agent.connect` for the fixed
`codex#team` fixture, through `/v3` with explicit consent and the current
`agent.preview` revision. The proxy verifies the recorded live service identity,
selected account, exact preview paths and sandbox-owned file tree. External paths,
symlinks, hardlinks, changed accounts, stale revisions, other agents and unseeded
sessions remain refused. Normal service authentication and Origin checks still apply.
The Codex installer only edits fixture files; it launches no agent or service manager.

To validate Diagnostics, change the sandbox's `home/accounts/team/AGENTS.md`, run
checks, review Repair, and apply it. Confirm that the integration check passes after
the automatic recheck. Inspect `home/install-manifest.json` and the fixture files;
record both success and refusal/error recovery. This permission does not apply to
real agent homes or any other D8 operation, and does not authorize executor launches.

## Select the affected surfaces

Write down each changed behavior and its expected result before exercising it. Include error and recovery paths that the change affects.

| Changed paths | Required live exercise |
| --- | --- |
| `src/api/`, `src/serve/` | CLI/API operations against the sandbox service, plus web behavior that consumes them |
| `app/` | Web app and tray popover through browser MCP; inspect relevant desktop tray integration when affected |
| `src/dashboard/`, `src/render/` | TUI in tmux; inspect text layout, navigation and changed actions |
| `desktop/` | Built desktop app through computer-use, including affected window/tray behavior |
| `src/exec/`, `src/supervisor/`, `src/tasks/`, `src/remote/` | Real delegation into the disposable sandbox repo, wait for completion, inspect result and record review |
| Other runtime paths, including `scripts/live/` | Exercise the changed commands and all surfaces that consume the behavior |

Combine rows for changes spanning areas. Remote live tests still require separate maintainer authorization under SEC-6; local validation does not authorize SSH execution. If authorization or infrastructure is missing, report the remote surface UNVERIFIED.

## Drive the surfaces

### Sandbox SSH stream faults

For a disposable full-session SSH task, the harness can arm one live-only
`pacer-ssh` stream transport fault before opening its viewer. In a sandbox,
that task reaches only the fake host (see [SSH and the fake host](#ssh-and-the-fake-host)).
Full sessions need the host prerequisites, such as glibc 2.17 or later, so run
this on a Linux machine; elsewhere, report the stream-fault surface UNVERIFIED.

```sh
bun run live stream-fault arm --id my-change --mode lost-input-ack
# or: --mode read-response-timeout
```

The first persisted `SESSION_PIPE` stream in that sandbox claims the fault.
`lost-input-ack` drops one input acknowledgement only after the host broker
accepted that frame's exact stdin bytes; the viewer must close without replay.
`read-response-timeout` drops one broker read response so the provider's
finite call deadline must close the viewer. The live guard proxies only the
bundled `pacer-ssh` child, passes all other frames unchanged, and does not
log session bytes. Its private `faults/<id>.consumed.json` contains only
fault mode, task ID, stream ID and time. Exercise one fault per dedicated
sandbox, verify the consumed proof and task outcome, then record a separate
CT-11 verdict. Other plugin children and ordinary guarded CLI commands keep
their existing launch path.

### CLI and API

```sh
bun run live pacer --id my-change -- status --json
bun run live pacer --id my-change -- tasks --json
```

For direct API calls, use `http://127.0.0.1:<session.port>` and read the sandbox `home/token` without printing it into evidence. Write requests retain the normal Origin and client-header requirements. Do not include bearer tokens, endpoint keys or native authentication in notes, screenshots or attachments.

### Web and tray

```sh
bun run live login --id my-change --screen sessions
```

Open the printed single-use `/app/auth?code=...` URL in your own browser MCP tool. The URL expires quickly; request another if it was already consumed or expired. Inspect the relevant screens, actions, loading/error states and tray popover view (the `/app/tray.html` URL after login). Attach screenshots and record observations. The harness has no Playwright dependency. Browser rendering alone does not verify native desktop tray behavior.

### TUI

Install tmux separately if it is unavailable; the harness never installs tools.

```sh
bun run live tui start --id my-change
bun run live tui keys --id my-change Down Enter
bun run live tui capture --id my-change --out tui-tasks.txt
bun run live tui stop --id my-change
```

The session is named `pacer-live-my-change`, sized 120 by 40, with the sandbox environment passed explicitly even when tmux's server already exists. `keys` accepts tmux key names. Captures go under `evidence/` (`--out` selects a filename). The dashboard requires a TTY. Do not approve integration installers or external environment changes from the dashboard. The guarded CLI refuses `update`; the D8 proxy refuses `update.apply`. Capture the observed result of any affected update flow.

### Real delegation

Run this from a planner session: executor-role sessions must not delegate onward. When the outer environment has `PACER_ROLE=executor` or `PACER_TASK_ID`, the guard exits **3** for `delegate`, `retry`, `answer`, `review --send-back|--retry-on`, `dispatch submit|child|retry`, and `api call` of `task.delegate`, `task.retry`, `task.retry_all`, `task.answer`, `task.takeover`, `dispatch.submit`, `dispatch.child`, `dispatch.retry`, `dispatch.answer`, `session.create`, `session.resume` or a `task.review` without an inline accept or reject verdict. `task.send` stays allowed, because it only types into a lane that is already running. An outer role is checked outside the sandbox and is not passed into it. Executors the sandbox launched are refused the same forms, except that its orchestrator may run `pacer answer q_...` to answer a workflow question. The guard covers `live pacer` and the guarded `pacer` on `PATH`; it does not cover delegation started from the dashboard or app through the D8 proxy. Pick an installed executor and use a small task appropriate to the change. All repository paths in briefs and `--repo` must refer to the disposable `repo/`, never the checkout being reviewed.

```sh
bun run live pacer --id my-change -- delegate \
  --goal 'Create a small greeting text file in this disposable repo' \
  --acceptance 'test -f greeting.txt' --executor codex --wait --json
# Use the returned task ID; wait can also resume an observation after a timeout.
bun run live pacer --id my-change -- wait <task-id> --json
bun run live pacer --id my-change -- tasks <task-id> --json
# Inspect the result, run its acceptance command in the disposable repo, then:
bun run live pacer --id my-change -- review <task-id> --accept --json
```

Record the task ID, actual executor, acceptance output, result and review. Use `--reject` when the result fails acceptance. Stop active tasks with `live pacer -- stop <task-id>` before teardown: stopping the service does not stop independently running executors. Fake executors cannot satisfy real delegation evidence.

### Desktop

Build the app using [desktop/README.md](../../desktop/README.md), then:

```sh
bun run live desktop --id my-change
# Or choose a built .app bundle or its executable:
bun run live desktop --id my-change --app <path>
```

The default is the built app under `desktop/src-tauri/target/release/bundle/macos/`. The harness launches the executable directly with sandbox env, bypassing app-instance reuse by the OS launcher. A sandbox shell shim preserves the guarded PATH during desktop's login-shell discovery. Drive the new window with computer-use, confirm its service origin matches the sandbox port, and inspect changed window/tray behavior. Launch success alone is not a PASS. Missing builds, platform support or computer-use access mean UNVERIFIED.

## Record and report evidence

Commands run through `live pacer` are recorded with argv, exit code and output truncated to 16,000 characters per stream. Capture longer output separately if it matters. Other harness observations and captures share `evidence/log.jsonl`. It is private sandbox data; login URLs may appear there. Inspect and redact evidence before sharing it.

```sh
bun run live note --id my-change --behavior 'Task completion appears' \
  --surface web --steps 'Delegate; wait; refresh tasks screen' --verdict PASS \
  'Completed task and review action were visible after refresh.'
bun run live attach --id my-change <screenshot-or-output-file>
bun run live note --id my-change --behavior 'Native tray refresh' \
  --surface desktop --verdict UNVERIFIED 'No built desktop app was available.'
bun run live report --id my-change
```

`report` writes `.work/live/my-change/evidence/report.md` with a per-behavior table: behavior, surface, steps, observed result and PASS/FAIL/UNVERIFIED. Notes without a verdict default to UNVERIFIED. With no behavior notes, the report explicitly remains UNVERIFIED. Commands alone never imply a pass. Record a separate note for every required behavior/surface pair; do not omit untested pairs.

PASS means the expected behavior was actually observed. FAIL means it was exercised and the observed result differed. UNVERIFIED means it could not be exercised or the evidence was inconclusive; explain the missing tool, budget, authorization or infrastructure. A fallback observation must state which part it covers and which integration is UNVERIFIED. CT-11 leaves those parts outstanding; do not report the task as fully verified.

Summarize the report counts, behaviors, surfaces, task IDs and limitations in the result and PR's **How tested** section, along with unit/typecheck results. Link the report path for local review. Everything under `.work/` stays untracked.

## Tear down

Stop or finish delegated tasks and close the launched apps first, then:

```sh
bun run live report --id my-change
bun run live down --id my-change --keep
```

`down` stops the sandbox proxy and inner service's dedicated process groups, waits for descendants in those same groups to stop, then closes the tmux session and deletes sandbox machine identity Keychain items when `--real-keychain` was used. Before signaling a group, it verifies the stored leader's birth/boot identity and that its process-group ID equals its PID. A changed identity, a missing leader with live descendants, an unavailable process observation or a group that does not stop within three seconds preserves the sandbox for inspection. Children that detach into another process group, including detached activity or plugin effects, are outside this group ledger. Independently running executors must be stopped separately.

`--keep` preserves the stopped sandbox and evidence; a later `down` without `--keep` removes it without signaling stopped groups again. Sessions created before process-group ownership was recorded cannot be torn down automatically: missing ownership metadata causes a refusal, not an inferred group kill. Inspect their process state and retained logs before arranging explicit cleanup. If startup fails, inspect the retained logs and process state before deleting its directory.

## Disposable desktop OTA fixtures

The `live ota` modes exercise the previous updater, which stays in the build so versions up to 0.22.0 can update ([ADR 0034](../decisions/0034-desktop-updates-never-blocked.md)). They do not exercise the app's own updater. A fixture build reads that updater's feeds under the loopback base address in `PACER_UPDATE_FIXTURE_FEED`, set at build time; release builds ignore it. See [The app's own updater](#the-apps-own-updater-adr-0034).

OTA preparation is an explicit harness mode. Use two disposable build bundles inside this checkout, such as builds copied under `.work/fixtures/`; never pass an installed app. The harness refuses sources outside the checkout or inside the destination sandbox, equal/overlapping sources, escaping symlinks, default service ports, and unowned or symlinked sandbox resources. Relative framework links whose targets stay inside their bundle are preserved.

```sh
bun run live up --id ota-check
bun run live ota prepare --id ota-check --from-app .work/fixtures/old.app --to-app .work/fixtures/new.app
bun run live ota exercise --id ota-check --scenario upgrade
bun run live ota cleanup --id ota-check
bun run live report --id ota-check
bun run live down --id ota-check --keep
```

`prepare` records a private resource ledger under `ota/record.json` before copying either app. It allocates separate current/candidate copies, a sandbox installation ID, and unique reserved service/recovery labels. It fingerprints both sources and the existing real service registration bytes without copying the registration into the fixture. Preparation never invokes a service manager or launches a native application. Cleanup of copies that have never been exercised does neither. Cleanup validates the ledger and canonical ownership again, removes only the recorded copies, and verifies that the sources and real registration bytes are unchanged. Unexpected resources, changed sources/registration, or unknown registration ownership preserve the sandbox for diagnosis. Generic `down` runs this validation before tearing down an OTA sandbox; `--keep` preserves the ledger and evidence.

For signed legacy-to-paired compatibility on macOS, run `bun run live ota build --id <id> --signer cert`. The fixed baseline uses the published bridge source recorded by the harness, compiled at synthetic version 0.2.3; the candidate uses the checkout snapshot at synthetic version 0.2.4 and contains Rust `pacer` plus compiled `pacer-core`. The build captures immutable source fingerprints and uses a disposable certificate pinned into the fixture lease and native components, plus a disposable updater key. Checkout versions remain unchanged. Exact feed/artifact fingerprints are recorded before `prepared`; incomplete builds grant no runtime mutation authority. This mode accepts no arbitrary source ref, signing key, feed, manager target or command; the one exception is `--baseline-tag v0.22.0|v0.22.1` (bridge layout only), which builds the baseline from that released tag instead of the published bridge source, to prove that a released app's own updater reaches the candidate. After such an install the candidate's service reports the update as idle rather than complete (ADR 0034); the upgrade scenario accepts idle only when the exercise transaction's native journal is committed. When an exercise ends unresolved, `live ota cleanup` and `live down` refuse the sandbox; boot out its `com.pacer.live.*` labels and stop its processes by hand, after saving its evidence. Cleanup retains immutable build sources and removes only recorded application copies and feed artifacts after registration ownership is settled. Only the host architecture is represented; this does not prove production signing or channel delivery.

Fixture apps have their own identifiers: `dev.pacer.desktop.fixture` for the app, plus `dev.pacer.desktop.fixture.cli`, `dev.pacer.desktop.fixture.native-shim` and `dev.pacer.desktop.fixture.update-helper`. The build sets the Tauri identifier in each source snapshot. In the published bridge snapshot it replaces the release identifiers with the fixture set, checking an exact count per file. A fixture app keeps its settings and consent in `<fixture home>/Library/Application Support/dev.pacer.desktop.fixture`. Release builds refuse these identifiers. The installed pacer app can stay open during native scenarios. Each managed and takeover exercise writes `real-app-before.json` and `real-app-after.json` evidence with installed app process identities, other app copies, the real service registration hash and loaded PID/process, the real CLI link, and hashes of stable config files including consent. A resumed managed exercise keeps the first pair and writes a numbered resume pair. Only the top-level `.window-state.json` is excluded because ordinary window use changes it. CLI-choice and takeover state remains hashed in the real app directory; the fixture writes its own copies under `<fixture home>`. Changed stable files, service, link or surviving process identities fail the exercise. If an installed app was running before but has exited after, the report records an explicit UNVERIFIED note; the fixture does not infer why it exited.

The fixed scenario names are `upgrade`, `startup-failure`, `helper-crash`, `interrupted-install`, `restore-failure`, `adopt`, `adopt-failure`, `attached`, `takeover`, `takeover-relink`, `takeover-dismiss`, `takeover-failure`, `takeover-crash`, `consent-use-app`, `consent-plain-existing`, `consent-use-app-busy`, `consent-use-app-dismiss`, `consent-use-app-restart`, `consent-gone-formula`, `own-link-repair`, `own-link-repair-failure`, `wrong-service`, `watcher-race`, `active-work`, `active-work-rollback`, `active-work-foreign`, `invalid-signature`, `corrupt-archive`, `wrong-architecture`, `incompatible`, and `offline`. Commands, feed URLs, signing keys, and arbitrary service targets are not accepted as scenario options.

Managed native scenarios require `ota build` and a fresh harness service with recorded PID, birth and boot identity. The driver verifies immutable bundle bytes, lease-pinned certificate signatures, exact compiled fixture policy and scoped native job inspection before handing off that one service process to the fixture desktop. It binds the native installation ID independently from signed bundle coordinates and the inspected registration, then follows the fixed explicit user flow through the public guarded proxy: disable automatic download for the exercise, check, download, and request restart. Evidence distinguishes each step from transaction admission and requires final public status, native readiness and cleanup. A successful signed build or idle download wait is not an upgrade result. Only one exact recorded request is authorized while the driver incarnation remains alive. D3, unrelated D8 operations and all real service targets remain blocked. Missing or uncertain proof refuses and records UNVERIFIED. A failed baseline startup can reuse its signed fixture only when no exercise or request was armed and the former driver, source service and desktop incarnations have all exited. The native service and immutable bundle are verified again before a new driver claims the startup under the ledger lock; previous identities remain in evidence. An armed or ambiguous transaction cannot use this retry.

`upgrade`, `startup-failure`, `helper-crash`, `interrupted-install`, `restore-failure`, `adopt`, `adopt-failure`, `attached`, `takeover`, `takeover-relink`, `takeover-dismiss`, `takeover-failure`, `takeover-crash`, `consent-use-app`, `consent-plain-existing`, `consent-use-app-busy`, `consent-use-app-dismiss`, `consent-use-app-restart`, `consent-gone-formula`, `own-link-repair`, `own-link-repair-failure`, `active-work`, `active-work-rollback` and `active-work-foreign` have fixed compiled fixture checkpoints. No command, environment variable or API parameter selects a fault. A marker is consumed durably once before the fixed effect; `interrupted-install` occurs before commit and must restore the original version; `own-link-repair-failure` consumes `own-link-bootstrap` after the own-link bootout and must restore the original registration. The `active-work` scenarios (ADR 2026-11-25) open two terminals in the fixture service before the restart. Each terminal's session host marks its lease a survivor.
- `active-work` must commit while a reservation with `survivors: true` holds only survivor leases, and keep both hosts as the same incarnations. The service logs one line per handover run (`pacer: handover (commit|request): signalled=N; …`). There must be exactly one `commit` run, whose summary counts the surviving sessions as kept running. No run may fail, and any later `request` run (the desktop's step-0 call) must have signalled nothing. Terminal hosts are not runners, so no run signals anything in this scenario: the no-second-signal check is only meaningful once a headless runner survives, which this driver does not start.
- `active-work-rollback` consumes `candidate-startup`. It must restore 0.2.3 with the hosts alive and log no handover run.
- `active-work-foreign` types a command into the first terminal through its session socket. In fixture builds, coverage builds the service and lease trees from every process and limits only judgements outside the trees to the fixture sandbox, so the shell and the foreign binary are seen. The command starts a `pacer`-named copy of `/bin/sleep` from an unregistered path, so the copy is a descendant of a survivor session host. The update must then:
  - prepare a transaction whose reservation admitted survivors;
  - end in a `pre_handoff` error refused by the service's coverage layer for a pacer inside a survivor's lease tree (`pacer: desktop update coverage refused: foreign=N lease-tree=M` with M ≥ 1);
  - have no native authorization;
  - keep the bundle at 0.2.3 and the hosts alive, and hand nothing over.

The admission samples are kept in `evidence/active-work-admission.json`. These drivers do not start a headless delegated task: the fixture service runs with a fixed `PATH` and no fake executor, so runner and executor-session survivors are covered only by unit tests. Other scenarios remain unavailable until their constrained driver is implemented. This implementation is not evidence that a native scenario passed: use the actual evidence report. Production builds compile out fixture authority and fault hooks.

The attached scenarios start from an external service instead of the bundled one. `ota build` also stages one standalone copy of the baseline CLI and its native shim under `ota/external/`, recorded by hash in the ledger. The compiled helper's fixed attach operation registers and loads that program under the lease's service label before Desktop starts, so Desktop sees an attached installation. `adopt` sends the explicit adoption through the guarded proxy and requires a committed adoption journal, a managed-branch readiness proof, the bundled CLI as the surviving service, and the expected new installation ID. `adopt-failure` fails the bundled service's readiness once through a compiled fault and requires the original registration, external service and installation to be restored. `attached` performs an app-only update and requires the exact external service incarnation and registration bytes to be unchanged. The native ledger permits the service label to switch only between its two cataloged registrations, only after the old job is absent and every recorded incarnation has exited, and keeps each superseded generation in history.

To validate adoption into the Rust/Core pair, use a fresh **unseeded** sandbox and build with `bun run live ota build --id <id> --signer cert --initial-layout paired --fixture-continue-old-service`, then exercise `adopt` or `adopt-failure`. Each case needs its own fresh build. The flag is valid only for a paired OTA build; it records the fixed old-service choice in the private fixture lease so the signed fixture Desktop queues its existing "Continue current work" action when Desktop 0.2.4 meets the external service at 0.2.3. Both paired `adopt` and `adopt-failure` builds need this choice: without it, Desktop waits at the old-service choice and never offers adoption. This fixed preset starts Desktop from the verified paired candidate at 0.2.4 while the standalone external service retains the immutable baseline 0.2.3 bytes. The default `bridge` layout remains unchanged. The paired layout also runs takeover scenarios with the candidate Desktop and helper in `current.app` while the external service retains the baseline. Unsupported scenarios are refused before native effects. It preserves the existing single adoption transaction and fault protocol. Success requires Desktop/service 0.2.4 plus exact Root/Core process, parent, incarnation and certificate evidence; restoration requires Desktop 0.2.4 with the original external service version 0.2.3 and no surviving candidate Root/Core. These checks supplement the native journal; declaring a paired layout or passing an app-only update is not paired adoption evidence. Keep first standard cleanup and the actual report with each case.

For adoption evidence, add `--baseline-process-type Standard --baseline-request-stages` to that build. The harness requires request stages whenever a Standard baseline is combined with `--fixture-continue-old-service`. They overlay a bounded request-stage tracing module on the published baseline source and are recorded in `source-snapshot.json`. The published bridge registers its service with `ProcessType=Standard`, and `pacer update` (v0.4.0 and later) reinstalls a Background registration as Standard, so this matches the registration real installations have (the fixture adds only the bounded request-stage tracing). The default baseline is the legacy `Background` registration. Under sustained disk load from other work on the host, a Background service at launchd darwinbg priority has been observed blocking its main thread in a file-system call for minutes. The desktop then logs `native update authority unavailable … Native update storage failed` (a native handshake timeout) and does not offer adoption until the service recovers, which can take many minutes or not happen during the run. Treat Background-baseline runs as an explicitly labeled legacy scenario, run on a quiet host. Report a stall under contention as UNVERIFIED, with load and `iostat` captured, not as a product failure.

### The app's own updater (ADR 0034)

`live app-update` builds and drives fixtures for the desktop app's own updater. Both versions come from this checkout: A (0.2.3) is installed as the lease's `current.app`, and B (0.2.4) is offered through a loopback feed in the Tauri static format.

```sh
bun run live up --id app-update-check
bun run live app-update build --id app-update-check [--cargo-target-dir <dir>]
bun run live app-update handoff --id app-update-check   # stop the sandbox's own service; the fixture takes its home and port
bun run live app-update serve --id app-update-check     # loopback feed: <sandbox>/app-update/feed, requests in feed.log
bun run live app-update launch --id app-update-check    # seeds consent and owner.json (owner desktop), starts A
bun run live app-update observe --id app-update-check <label>
bun run live app-update stop --id app-update-check
```

`build` reserves the same compile lease as `live ota build`, generates a disposable updater key, and compiles both apps with `--features ota-fixture` and `PACER_UPDATE_FIXTURE_FEED=http://127.0.0.1:<port>/`. A fixture build reads `stable-2.json` and, on the nightly channel, `nightly-2.json` under that address. It writes the signed B archive and `stable-2.json` into the feed folder. Scenarios change the feed folder's files (a corrupt archive, a nightly feed) between runs. Temporary files go to `<sandbox>/app-update/tmp`.

A fixture app exits at start unless `HOME` and `PACER_HOME` are the lease's home and `PACER_PORT` is its port. Its relaunch after an update passes those variables to `open`, so the new version starts in the same sandbox. The fixtures use the TypeScript CLI as the bundled `pacer` and ad-hoc code signatures; they do not prove the Rust/core pair, the release certificate or Gatekeeper.

`observe` appends the app and CLI versions, the fixture processes, service health, `launchctl print` of the lease label, the old updater's folders, and the update lines of `desktop.log` and `serve.log` to `<sandbox>/app-update/observations.md`. `scripts/live/app-update-plant.ts plant <home>` plants a stuck old update (a `recovery-failed` record, its admission reservation and a RecoveryFailed journal) with the real store and admission code; `inspect` reports them and whether work can start.

`build` also signs a third release C (0.2.5) for scenarios that need a second update (the nightly channel, an install from the failure page). C's archive and `feed.json` stay under `<sandbox>/app-update/third` and the disposable updater key under `<sandbox>/app-update/key`, so a scenario can publish C or re-sign a file; the key trusts only this lease's fixtures. `live app-update reset` puts A back as `ota/current.app` between scenarios; it refuses while the lease's desktop executable is running, including a copy relaunched under a new pid. `bun scripts/live/app-update-ui.ts <id> texts | click <name> | capture <png> [light|dark]` reads and drives the running fixture's main window through the accessibility helper, found by the lease's own executable.

`PACER_LIVE_ROOT=<absolute path ending in /.work/live>` places every sandbox there instead of `<checkout>/.work/live`. Use a path on the boot volume when the checkout is on an external disk, because macOS asks about removable volumes and launchd refuses logs there. The harness refuses a root inside the real install (`~/.pacer`, `/Applications/pacer.app` and the other guarded paths), and every path an option names (a hold file, a planted home, the installed fixture app) must resolve inside its sandbox, so `..` cannot leave it.

Two opt-in variables help a live S8 run of `live ota exercise`:

- `PACER_LIVE_OTA_UPDATE_FEED=http://127.0.0.1:<port>/` at `ota build` points the candidate's own updater at a loopback feed instead of the default dead address `http://127.0.0.1:9/`. Any other form is refused.
- `PACER_LIVE_OTA_HOLD_BEFORE_RESTART=<file inside the sandbox>` makes the exercise write that file once the candidate is downloaded and wait up to 15 minutes for `<file>.go` before it asks for the install, so a person or agent can start work under the old service first. The file must not exist yet.

### Service takeover fixture

Build each takeover scenario from a fresh sandbox with `bun run live ota build --id <id> --signer cert --initial-layout paired`. The certificate SHA-1 is compiled into the lease. The build records two ordinary standalone CLIs without native OTA authority or fixture policy, signed ad hoc and hashed in the lease ledger. The fixed `--ota-fixture-attach-takeover` helper registers only `<fixture home>/.local/bin/pacer`, copied from the staged candidate CLI. The second CLI supplies a changed identity for the dismissal probe. Preflight must prove that this regular file fails the lease's static release verification before the desktop starts. Consent has `keep: false`; no symlink is seeded. The real service label, terminal command and data home are excluded.

`takeover` confirms replacement of the detected service before the version gate. It requires a committed takeover journal, the bundled CLI as the registered and loaded service, the service snapshot's desktop update ownership `managed`, Settings → Updates without the replaced-service reason, unchanged `token` and `strategy.yaml`, unchanged original command bytes, and no relink. `takeover-relink` also requires a timestamped backup and a symlink to the bundled CLI. `takeover-dismiss` requires **Not now** to persist, Settings → Updates to show the replaced-service reason and **Review service replacement** (which must reopen the bundled page), a relaunch with the same executable identity to skip the offer, and a changed binary to re-offer the choice. `takeover-failure` consumes the compiled `takeover-startup` checkpoint and requires restoration of the original registration and running executable identity, then the **Kept your current service** page. `takeover-crash` consumes `takeover-switch`, exits the helper after the registration switch, and requires the in-progress page while the independent recovery job restores the original service, no desktop install, start or sign-in in that interval, then the restored page. When the source-built CLI remains the service (`takeover-dismiss`, `takeover-failure`, `takeover-crash`), the driver ends its own fixture desktop before completing, and cleanup stops only that exact verified service, because the CLI has no OTA authority to acknowledge fixture cleanup. Each journal step records `outcome` (`ok` or `failed`); restored and recovery-failed journals carry a short public reason code such as `verify:unavailable` or `interrupted:switch-registration`, which the desktop maps to plain copy. Every page check also rejects internal state names and reason codes in the page text.

First-run consent scenarios start from the same paired attach, but seed neither `consent.json` nor `owner.json`. The driver walks Welcome → Consent → Existing. `consent-use-app` clicks **Use this app's pacer**, requires the terminal command to stay a regular file (no symlink) while the takeover journal is still pending, a committed takeover journal with relink-after-commit (timestamped backup plus symlink), `owner.json` owner `desktop`, Settings → Updates without the replaced-service reason, and no managed-install retry loop in `evidence/native-desktop.log` (including `managed service install refused`). `consent-plain-existing` clicks **Agree and continue** then **Keep mine**, requires `keep:true` and `cli-choice.json`, no takeover journal and no relink. `consent-use-app-busy` seeds a queued task before UseApp, requires the app to stay usable and log a wait for tasks/terminals with no journal while busy (and no early relink during that wait), then a commit with relink once the hold is cleared. `consent-use-app-dismiss` reaches **Review service replacement** → **Not now** while the hold is pending (Settings may already be open after connect), requires a persisted dismissal, no early relink, and no journal after idle. `consent-use-app-restart` quits mid-wait, clears the hold, relaunches, and requires the normal ADR 0011 offer with no automatic move and no early relink. `consent-gone-formula` seeds `owner.json` owner `cli` naming the attached path and deletes that program before Desktop starts so the KeepAlive job stays listed against a missing binary; Welcome → Consent (**Agree and continue**) must rewrite the registration to `Contents/Resources/pacer` with the fixture `HOME`/`PACER_HOME`/`PACER_PORT`, load the bundled service, answer through the public proxy, leave `owner.json` owner `desktop`, show Settings ready, leave real-app evidence unchanged, and never log `managed service install refused`.

Own-link repair scenarios use `--ota-fixture-attach-own-link` instead of attach-takeover: `owner.json` owner `desktop`, the terminal path is a symlink to the bundled CLI, and the registration's argv[0] names that link while the loaded process is the bundled CLI. Consent is seeded so the desktop connects without onboarding. `own-link-repair` requires exactly one repair commit in `evidence/native-desktop.log` after a watcher-interval settle, the registration rewritten to `Contents/Resources/pacer`, the service answering, Settings ready without the progress page, and the symlink unchanged. `own-link-repair-failure` consumes the compiled `own-link-bootstrap` checkpoint after bootout and registration rewrite, requires the original registration bytes restored and loaded, the exact `original registration restored; not retrying this launch` log line once (and zero `restore also failed`), the service answering, no second repair this launch after the watcher settle, and Settings ready with the progress heading absent. Own-link drivers record notes and optional page captures under `evidence/`; they do not require the full takeover screenshot set.

The driver fixes a theme per scenario (light for `takeover`, `takeover-dismiss`, `takeover-crash` and `consent-plain-existing`; dark for the others, plus a dark relaunch in `takeover-dismiss`) and captures the offer, progress, restored and Settings pages under `evidence/` for takeover and consent scenarios. It records a Tab-order check of the offer with default keyboard settings in `takeover-offer-tab-order.json`, and per-scenario observed values in `takeover-observed.json`, `consent-observed.json` or `own-link-observed.json` and the report. No fixture fault reaches the recovery-failed page; report it as UNVERIFIED. Record native and VoiceOver surfaces not exercised as UNVERIFIED.

Successful upgrade and restoration checks also require completed reservation
release and recovery-job retirement, followed by independent observation of the
exact Desktop and service incarnations in the readiness proof. A terminal journal
written before those processes disappear is insufficient evidence of success.

The deliberate `restore-failure` case leaves the service unavailable. Its driver
therefore requires an authorized terminal native journal, both consumed fault
receipts, the retained admission reservation and independently observed absence
of the service and desktop. It does not manufacture a public API response while
the service is down. Successful upgrade and rollback still require matching
public status and fresh native readiness proofs.

After a successful exercise, cleanup uses only the helper's fixed compiled-lease retirement operation. It reserves admission, verifies and gracefully closes exact native desktop peers, waits for their incarnations to exit, and retires only the ledger-owned jobs before removing disposable copies. Unknown processes or registrations, incomplete exercise, and `recovery-failed` preserve all resources for diagnosis. Keep data and recovery files in place; do not use a reinstall or an unscoped manager command as cleanup. Developer signatures cannot establish production signing, notarization, other-architecture or delivery evidence.

A fixture baseline that failed before becoming ready has a separate constrained cleanup path. It requires the original driver, source service and desktop to have exited, no update request or transaction ever armed, and exact signed diagnostics compiled for that same lease. The diagnostics reserve idle admission before retiring the unique recorded job; unavailable or uncertain proof preserves the sandbox. Diagnostic corrections retain prior binaries, descriptors and source fingerprints in an append-only history (at most four attempts). This mechanism accepts no arbitrary command, process, service label or build key, and is absent from production authority.

### Certificate-signed fixtures

The legacy-to-paired builder requires `bun run live ota build --id <id> --signer cert`; its ad-hoc default is refused. It signs both fixture versions with one disposable self-signed code-signing certificate. The certificate's SHA-1 is compiled into the fixture lease, so every native check also pins it, as an interim release build pins the project certificate. The private keychain is deleted after the build. Use it to exercise the interim signer's requirement strings end to end (`upgrade`, `startup-failure`, `adopt`). Cleanup diagnostics for a failed startup are unavailable for certificate-signed fixtures. A disposable certificate is not evidence for the release certificate, CI signing, Gatekeeper or the first-install flow.

## Agent control commands

The harness exposes a single JSON contract for `web`, browser `tray`, `tui` and
native `desktop` targets through `targets`, `inspect`, `act`, `wait`, `assert`,
`capture`, `scenario` and `doctor`. Actions carry target generations and revisions;
coordinate input additionally carries a recent capture ID. Delivered or uncertain
actions attempt an automatic evidence capture and are never repeated implicitly.

Native desktop control can also bind to the existing Desktop after a completed,
committed managed OTA `upgrade` fixture. The harness rechecks its compiled lease,
signed candidate bundle, native transaction/readiness proof, exact jobs and process
incarnations, guarded service identity and authenticated capture windows. This
binding stays in memory: it does not populate ordinary desktop ownership fields
or let generic teardown stop an OTA participant. Native ledger retirement remains
responsible for that process. Never edit session metadata or launch a second
Desktop to make control pass.

This enrollment refuses active, failed, restored, adoption and attached
transactions, missing capture workers, uncertain identity and restarted processes.
Resolve a new command after a legitimate restart; permissions are still required.
Initial collection runs lazily under the command's `--timeout-ms` budget, and each
input rechecks authority. A deadline returns `command_timeout`; a read-only native
inspector may finish within its existing child timeout afterward, but cannot
cause late input or restart collection under a diagnostic capture budget. Normal
`doctor` uses the same command budget. Explicit `--request-accessibility` retains
the existing 190-second overall ceiling (including the native prompt's 180-second
limit); it does not bypass permission or ownership checks. Missing evidence stays
UNVERIFIED. Enrollment does not claim atomic serialization with a concurrent
update, and native PID/start-identity checks remain required at delivery.


The ordinary desktop app opts in with `capture: true` on v3 `client.register`,
receives its per-instance `capture_worker` credential, and reports its owned
main/tray window IDs. Clients that do not opt in and v2 registrations receive
no capture credential; v3 rejects capture opt-in from non-desktop clients.
Window captures may fall back to an explicitly labelled
external capture; content captures never substitute a different surface.

Native macOS input and VoiceOver checks require Accessibility and screen recording
permission. `live doctor --surface desktop --request-accessibility --json`, or
**Settings → Diagnostics → Enable native checks**, opens System Settings and a
draggable hosting-app chip. The chip follows the selected Settings window without
AX access, remains visible across focus changes, and verifies a read of the exact
owned desktop window before setup succeeds. Missing native or speech evidence is
reported as UNVERIFIED.


## Service upgrade with running work

When the pre-feature fixture is installed, do not use the fixture app's Update, Install, or service actions. Its old service code can target the normal service label. Use only the live upgrade harness commands and its guarded CLI allow-list.

These scenarios validate runner handover, session-host survival and the upgrade report with real agents (Claude Code and Codex). They need macOS. They also need an **unseeded** sandbox (agents use your accounts) that you stop first, because the fixture service takes over the sandbox's home and inner port:

```sh
bun run live up --id upgrade-check
bun run live down --id upgrade-check --keep
bun run live upgrade build --id upgrade-check   # 0.11.0 (pre-feature), 0.13.0 and 0.13.1 fixture builds + file feed
```

The feature builds are compiled with a native fixture lease, so the service registers under `com.pacer.live.<nonce>.service`, never `com.pacer.serve`. `live upgrade pacer -- <args>` runs the installed fixture CLI with the fixture home and feed. The pre-feature build permits only `status`, `delegate`, `task`, `help`, `version` and `update` with both `--no-restart` and `--no-reinstall`; it refuses API, app, dashboard and service commands. Its old service code targets the real label, so `live upgrade kickstart` restarts the fixture job after its guarded update. The feature builds refuse service and installation commands and require `--no-reinstall` for updates. `live upgrade identity --task <id>` (or `--terminal <id>`) records the runner, wrapper or host and agent process identities. Record one before and one after each upgrade: an unchanged agent identity proves that the agent never restarted. Finish with `live upgrade cleanup`, `live report` and `live down --keep`.

For a Settings → Updates install, start the baseline feature fixture, then run `bun run live upgrade login --id upgrade-check --screen settings` to print a single-use URL for that fixture app. Open that URL and install the candidate from Updates. The `login` command accepts an optional `--screen <screen>` and refuses the pre-feature build. Record running task and terminal identities before and after the install, the update result in Settings, and the fixture service version.

To exercise the failure path once, run `bun run live upgrade fail-handover --id upgrade-check` before installing from Settings. It creates a `handover-fail-once` marker in the sealed fixture root. The next matching fixture recovery consumes the marker and raises `Forced fixture handover failure`; a later recovery proceeds normally. The marker is never read in a release build without the compiled fixture lease. Capture the failed restart message, confirm the marker was consumed, and compare task and terminal identities to show running work survived. Create a fresh fixture for a clean install after this scenario.

Configure accounts once inside the fixture home while a feature build is installed, for example `bun run live upgrade pacer --id upgrade-check -- account add claude live-claude --home "$HOME/.claude"`, and do the same for Codex.

| Scenario | Start | Steps | Pass when |
| --- | --- | --- | --- |
| `upgrade-headless` | `start --from baseline` | Delegate a headless task whose brief runs `sleep 120` before writing a file. Record identity mid-turn. `pacer -- update --to 0.13.1 --no-reinstall`. Record identity. | The update prints "Updated to v0.13.1. … kept running; 0 stayed on the previous runner." The agent identity is unchanged, the runner identity changed, `runnerPacer` is 0.13.1, the timeline shows "Reattached on v0.13.1", and the task completes with its report recorded once. |
| `upgrade-interactive` | `start --from baseline` | The same with an interactive task, with a web viewer attached during the upgrade. | Same as above. The session host identity and `session.version` (0.13.0) are unchanged, and the viewer reconnects with output intact. |
| `upgrade-strict` | `start --from baseline` | A strict managed task (`dispatch` work) mid-turn, then update. | No requeue, one attempt, and the guard still accepts `dispatch.enforcement.denied` checks after the handover. |
| `upgrade-terminal` | `start --from baseline` | Open a terminal and run a long command (`for i in $(seq 1 300); do echo $i; sleep 1; done`). Update. | The terminal host and shell identities are unchanged, and the window reconnects with output intact. |
| `upgrade-first-hop` | `start --from prefeature` | Start a headless task and a terminal. `pacer -- update --to 0.13.1 --no-reinstall --no-restart`, then `kickstart`. | No runner is signalled (`handover` stays null). The old runner finishes the task on 0.11.0 code, and the terminal keeps running. |
| `upgrade-rollback` | after `upgrade-headless` on 0.13.1 | Start a task. `pacer -- update --to 0.13.0 --no-reinstall`. | The 0.13.1 runner and host keep working under the 0.13.0 service, nothing is signalled, and the task completes. |
| `upgrade-install` | `start --from baseline` | Scenarios 1 and 4, but replace the binary with `pacer -- update --to 0.13.1 --no-reinstall --no-restart`, then `live upgrade install` (bootout and bootstrap). | Same as scenarios 1 and 4, and the install prints "Restarted on v0.13.1. …". |

Linux: on a disposable Linux account with no other pacer service, install a 0.13.0 build as a user unit and repeat `upgrade-headless` and `upgrade-terminal` with `pacer update`. Until that runs, report Linux as UNVERIFIED.

## Disposable CLI updater validation

`bun run live up --id bridge-update --seed ui`, then `bun run live updater --id bridge-update`, exercises the compiled CLI updater against fixed loopback releases. This is the approved bridge-plan fixture (the companion is a copy of the compiled binary), not a paired Rust release or desktop OTA test.

The command accepts only an explicit sandbox ID. It refuses unseeded/stopped sessions, noncanonical/symlinked or unowned directories, group/other-writable paths, and an existing fixture directory. It compiles synthetic0.0.1/0.0.2 builds from the checkout into the sandbox and uses new private install, HOME, config and temporary directories for each scenario. It supplies fixed `--no-restart --no-reinstall` flags and accepts no binary paths, release URLs, commands or scenario overrides. Ordinary D3/D8 update refusals remain unchanged.

The six fixed checks cover an existing pair, adding the companion, a legacy manifest, checksum refusal, smoke refusal, and restoring the previous core after a front-door commit failure. The last case uses a controlled script that removes only its own known staged fixture path during its version probe; it induces a real rename failure after core installation. Expected refusals count as PASS only when the exact error, unchanged installed bytes/versions and cleaned staging files are observed. Successful updates require new versions and exact previous-byte backups. This proves the transaction path; it does not certify interruption recovery, real service restart, integration refresh, production signing or distribution.

On macOS the real updater consults read-only code-signing identity metadata. The fixture checks before and after every scenario and refuses when the normal local signing identity exists, so it cannot deliberately use that private key. This is a cooperative test assumption, not protection against a concurrent same-user keychain change. Bun's ad-hoc fixture signatures are not production signing evidence. Compilation uses an isolated environment and does not invoke the local signing helper.

Results are recorded in the session report and `updater/<scenario>/result.json`. Run `live report` then `live down --keep` to retain evidence. There is no general update allow flag or permission to use a real installation as a fixture.

## Disposable integration refresh fixtures

`bun run live up --id integration-refresh`, then
`bun run live integrations --id integration-refresh`, exercises the checkout CLI
and real service startup against default and named account folders inside a
private fixture. The command accepts only an explicit active unseeded sandbox ID;
paths, commands and environment overrides are refused. It uses private HOME,
PACER_HOME and agent configuration directories and never reads or copies native
credentials, invokes a service manager or signs an agent in. Existing fixture
directories are preserved rather than reused.

Fixed checks cover old-but-intact assets at startup, health availability, named
account targeting, repeat startup without manifest writes, unrelated settings,
customized-file conflicts and retry after conflict resolution. Evidence is added
to the session report. This file-only fixture does not certify real executor
consumption, native hook invocation, remote hosts or native trust approval; record
separate evidence for applicable launch paths. Ordinary guarded
`integrations refresh` calls are refused under D3. Finish with `live report` and
`live down --keep`.

## Disposable core self-repair validation

Run `bun run live up --id core-repair --seed ui`, then `bun run live repair --id core-repair`. This fixed mode builds a Rust front door and two compiled Bun cores in the owned sandbox. It exercises missing and mismatched core repair, checksum and version-smoke rejection, and disabled/read-only installation directories against an own-version loopback feed. Successful cases require the exact verified core bytes, an unchanged front door and no repeat download on the next invocation. Refusals require the previous core to remain unchanged; disabled/read-only cases must make zero feed requests.

The command accepts only a sandbox ID and uses the updater fixture's canonical ownership and evidence checks. Each case gets a private install directory, HOME and temporary directory. It accepts no binary, command, URL or scenario override, and grants no authority to ordinary guarded commands. On macOS it refuses a real local signing identity before and after each scenario. It also compares those compiled artifacts' stdio, HTTP authentication/rejection headers, SSE and WebSocket frames using disposable services and a deterministic Unix-socket peer under the fixture's private temporary directory. Finally, the actual shell installer installs a fixed0.0.2 pair into a private prefix, and that installed front door updates both files to0.0.3 with fixed `--no-restart --no-reinstall`, preserving exact backups. The installed pair also downgrades through its updater to a fixed single-binary bridge. The bridge replaces the front door and ignores the stale `pacer-core`; that companion and its backup remain byte-identical, while `pacer.bak` retains the previous Rust front door. A fixed private preload positive control also checks that ambient runtime options cannot alter the core through the front door's version probe or command invocation. The same private fixture checks setup-help forwarding, generates and invokes a Codex hook with the Rust `PACER_BIN`, and captures the fixed service installer registrations before deliberately refusing activation and verifying rollback. Those captures do not claim a loaded manager service or successful onboarding. No executor work is delegated. This validates core repair, transport forwarding, shell installation, startup environment and CLI paired replacement; it does not certify published channel delivery, production signing, service restart or desktop OTA. Results remain under `repair/<scenario>/result.json` and the live evidence report. Run `live report` and `live down --keep` afterwards.

### Private OTA request diagnostics

The guard proxy appends best-effort HTTP diagnostics for the six fixed fixture
update operations to `evidence/ota-request-trace.jsonl` in its own session. Each
request gets a fresh random diagnostic correlation ID, operation, fixed stage
and outcome, elapsed milliseconds, and HTTP status when available. Request IDs,
nonces, tokens, bodies, paths and arbitrary error text are excluded. Non-update
traffic does not produce these events. There is no diagnostics endpoint or flag.

Stages cover `body` collection and JSON parsing, `initial-policy` recorded-request
checks, `native-ownership` inspection, `final-policy` recheck, `forward` dispatch
or D8 refusal, and `upstream` response headers or transport error. `start` without
a terminal outcome locates the last observed boundary; it does not establish why
execution stopped. An upstream `response` records header arrival, not completion
of a streamed body, transaction admission, native restart, readiness or cleanup.
Wrong-method requests to those same fixed paths can reach the upstream under the
existing proxy policy; their forwarding traces do not establish authorization.

The file is private (0600), and its session/evidence directories must be canonical,
owned and private (0700). Symlinked, multiply linked, nonregular and incorrectly
permissioned files are refused. A non-waiting private append lock bounds the file
to 1 MiB; full files, lock contention, stale locks and any observer/write failure
silently omit diagnostics without changing authorization or HTTP behavior. The
writer rechecks directory and opened-file identities before writing; like the
harness's other private files, it assumes no hostile concurrent same-user edits.
Missing or capped traces remain inconclusive. Do not reset requests, leases or
native resources to obtain a new trace. Synthetic loopback forwarding/refusal
checks validate these diagnostics only; native update/tray/retirement acceptance
remains UNVERIFIED until independently exercised.

Native accessibility inspection binds the selected visible CG window to a unique
AXWindow with the exact owned PID, matching title and global rectangle (at most
one point of rounding per coordinate or dimension). Missing, mismatched or
ambiguous accessibility identity fails closed. Cyclic or aliased AX nodes are
detected with CFEqual and mark the observation truncated. Native action failures
report `not_delivered` only before a platform mutation is attempted; later errors
report `unknown` and must not be retried implicitly. This classification does not
prove that the intended effect completed.

## Fixed TypeScript publication fixture

For the three TypeScript publication boundaries, start a UI-seeded sandbox and run
`bun run live publication --id <seeded-id>`. The fixed command creates a fresh
`publication-fixture/` under the owned sandbox home after the same canonical
ownership and health checks as the settings fixture. It publishes an alert with
astral text across the title and body cutoffs, reads the persisted outbox and
latest snapshot plus API snapshot and event, reads a valid strategy whose first
comment crosses the description cutoff, and invokes the real `account.test`
handler with a fixed failing endpoint transport. It checks returned and
persisted error detail. No agent command, credential or external endpoint is
used. Stale temp files are planted before a 1002-event publication to force
outbox rotation and verify that both stale files survive. The fixture accepts
no values, paths or command overrides and leaves
ordinary D8 refusals in place. Run `live report`, then `live down --keep`.

## Fixed native config-write fixture

Start `bun run live up --id config-writes --seed ui --front-door rust --native-test-ops`,
then run `bun run live native-config --id config-writes`. The fixed fixture exercises
`strategy.use/save/remove`, `routing.set`, `runner.set/reorder/remove`, and
`notifications.get/set` over protocol-3 stdio and authenticated public HTTP on
fresh, owned fixture services. It seeds malformed UTF-8 in an unrelated notification
setting and a legacy off preference to verify environment-dependent migration and
replacement decoding during writes. The service receives `PACER_AGENT=alice`; saved
headers must retain that author. Block-routing cases exercise CRLF preservation,
trailing mapping-key spaces, middle-rule deletion errors and CRLF error excerpts.
It also saves a
`0.000001` planner reserve to check YAML number bytes. `runner.set` model cases
check connection-account models and a seeded fresh OpenCode listing cache
natively, including refusals with closest-model hints; a seeded stale listing
is listed natively through a stand-in `opencode` that the fixture home puts
first on `PATH`, and its call log is compared. The guarded CLI pass skips that
discovery case so the sandbox service never runs a real `opencode`. It compares each result and
persisted file state with `PACER_FORWARD_OPS=*`, verifies native execution traces,
delayed stdio save timestamps, endpoint-plugin synchronization, protected/invalid requests, private
route refusal and public SSE replay of configuration and strategy-switch events.
It then exercises every native operation with the ordinary guarded CLI through
the sandbox's public proxy, recording results and persisted strategy state in
`native-config-fixture/cli-results.json`.

Only fixed synthetic strategy/account declarations are used. Fixture homes and
agent configuration locations are private and disposable; no agent runs, native
credentials, installed service or service-manager action is involved. The command
accepts only a sandbox ID and refuses existing fixture roots, unseeded sessions,
real Keychain mode and non-Rust/non-test builds. Ordinary D3/D8 guards remain in
force. Files and logs remain under `native-config-fixture/` for inspection. Run
`live report`, then `live down --keep`. The fixture records each desktop operation
as UNVERIFIED under the scoped desktop exception in `.project/decisions.md`.
Separately exercise web and browser tray controls, and TUI
settings actions. For operations without a direct UI control (for example TUI
strategy save/remove), verify the resulting list or detail after a guarded CLI
write and state that distinction in the evidence. API fixture success alone does
not verify client rendering.

## Fixed native host-effects fixture

Start two fresh Rust test-ops sandboxes, then run the fixture against both:

```sh
bun run live up --id host-native --front-door rust --native-test-ops
bun run live up --id host-forward --front-door rust --native-test-ops --native-forward-ops host.check
bun run live native-host-effects --id host-native --forward-id host-forward
```

Before any request or write, the fixture checks both sandboxes: `ssh` on each sandbox's `PATH` must be exactly the sandbox fake (`bin/ssh`, a private regular file with the expected bytes), and neither sandbox may have used its fake host, hold fixture output or declare hosts. If either check fails, it refuses without touching either sandbox. It then declares two fixed hosts in each sandbox's `home/strategy.yaml`: `fakehost`, which reaches the fake host, and `downhost`, which the fake refuses. The fake host gets `setsid` and util-linux `script` stand-ins and the declared account home, so its prerequisites can pass on any OS. Through the guarded public proxy it runs `host.check` for each host and checks:

- the reply is `{job}` and the job settles (`passed` for `fakehost`, `failed` with an unreachable `ssh` step for `downhost`) through `job.get`;
- the private `state/jobs/<id>.json` file equals `job.get`, and `state/host-checks.json` holds the same checks;
- public `/v3/events` delivers `job` events from `running` to the settled state;
- the fake ssh log shows calls for exactly the two fixture hosts.

In the native sandbox, it then runs the guarded CLI `host check fakehost --json`, which must write the same `host-checks.json` checks and facts. It sends `host.clean` and `host.repo.setup` through the proxy and `host setup` through the guarded CLI. D8 and D3 must refuse them; the fixture records their op-level behavior as UNVERIFIED, because the end-to-end differential tests are that evidence. Finally, it compares both sandboxes' replies, settled jobs, `host-checks.json` entries and SSE job event sequences, ignoring IDs, PIDs, timestamps and sandbox paths, and writes `native-host-effects/results.json` in the native sandbox (or `difference.json` on a mismatch).

Native dispatch evidence comes from the `PACER_DEBUG_NATIVE` trace in `logs/serve.log`. A `native job.get` line must be present in both sandboxes. The forced-forward sandbox must have no `native host.check` line. In the native sandbox, one `native host.check` line per check records native dispatch as PASS. No line records it as UNVERIFIED, meaning that revision still forwards `host.check` to the TypeScript core, and the parity verdict then covers only the forwarded path. Any other count fails. The fixture accepts only the two sandbox IDs and refuses reused fake hosts, strategies that already declare hosts, core fixtures, other forwarded operations and real Keychain mode. Run `live report` and `live down --keep` for both sandboxes.

## Fixed settings save fixture

`bun run live settings --id <seeded-id>` exercises the real `config.set` handler
in a fresh, exclusively created `settings-fixture/` home inside an active,
healthy UI sandbox. It takes no setting, path or value arguments. The fixed
scenario saves `pacing.policy=even`, reads it back, verifies an invalid policy
is rejected without changing the file, and restores the original `priority`
policy and config bytes. It refuses existing fixture directories, redirected
paths and unsafe evidence files. No subprocesses, real accounts or integrations
are used. Fixture files remain with the sandbox for inspection.

D8 now forwards network `config.set` requests for every known key except a
planner change that would connect integrations (see the D8 section), so Settings
saves through the public proxy can be exercised directly. This fixture still
validates only handler persistence and validation, not the browser's saving
indicator, rollback rendering, concurrency, planner integration side effects or
other settings. Record those surfaces separately or mark them UNVERIFIED.

## Test temporary files

The test preload redirects `TMPDIR`, `TMP` and `TEMP` into the disposable test
home. This contains raw `mkdtemp(os.tmpdir())` allocations and subprocess temp
files as well as helper-managed fixtures. Normal teardown, SIGINT and SIGTERM
remove them; `PACER_KEEP_TEST_TMP=1` preserves them for debugging. SIGKILL and
machine failure cannot run teardown; the existing ownership-aware startup sweep
handles stale managed roots on a later run. Hard-coded temp paths and surviving
child processes are not covered by environment redirection. This does not scan
or delete arbitrary historical temp folders.

For synthetic interactive messaging, `live up --waiting-session-fixture` starts
five disposable waiting tasks without an executor. Their task and question IDs
are in `home/waiting-fixtures.json`; each run's `input` file records delivered
bytes. The `stale` task has a superseded question. The fixture is incompatible
with seeds, and `live down` stops its process group. This fixture does not replace
validation with a real executor where CT-11 requires one.
