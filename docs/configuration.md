# Configuration

The default strategy is `~/.pacer/strategy.yaml`; `PACER_HOME` changes the state root. `pacer init` writes a detected starter, or adapt [examples/strategy.yaml](../examples/strategy.yaml). Authenticate each provider through its own CLI.

This minimal strategy uses Claude Code as planner and Codex as executor:

```yaml
planner: claude-code
providers:
  claude-code: {usage: quota}
  codex: {usage: quota, allow_paid: false}
pacing:
  policy: priority
  order: [codex]
  planner_reserve: 15
routing:
  - default: [codex]
```

The legacy `providers:` schema is no longer converted. A strategy that still uses it is refused (``invalid strategy ...: the legacy `providers:` schema is no longer supported``) with a hint to run `pacer config migrate` from the last TypeScript release, which converts it to `accounts:` and `runners:` and saves the original beside it as `<strategy>.pre-accounts.bak`. The Rust `pacer config migrate` verb only reports that a current strategy needs no change; it is retired with the TypeScript CLI.

## Providers

Native IDs are `claude-code`, `codex`, `cursor`, `grok` and `agy`. Other provider IDs need `via: opencode` and a `model` such as `provider/model`. See [executors](executors.md).

| Usage | Meaning and required fields |
| --- | --- |
| quota | Local Claude/Codex rate-limit readings; OpenCode-routed quota requires `quota_source: arkcli`. |
| reactive | Available until a recorded/detected limit expires; default `cooldown: 6h`. Cursor, Grok Build and agy use this by default. |
| metered | OpenCode token totals against `budget: {weekly_tokens: 20M}`; this budget is required. |
| unmetered | No usage quota measurement; suitable for local models. |

Confirmed exhausted budgets exclude providers when `allow_paid` is false. `allow_paid` permits execution beyond a measured budget, but never overrides a user block or confirmed unavailability, purchases credits or configures billing. Durations support `s`, `m`, `h` and `d`. Native providers may set `model`; Cursor, Grok Build and agy cannot use `quota`.

Use `pacer account set <name> --allow-paid true|false` to change the `allow_paid` setting for an account. When enabling paid overflow, pacer displays a warning that it may launch the account after its included quota is used up, which can spend paid credits. The account list shows `· paid overflow on` for accounts with `allow_paid` enabled. Like other `pacer account` changes, it first converts a legacy `providers:` strategy to accounts and runners and keeps the original as `strategy.yaml.pre-accounts.bak`.

Reactive accounts (usage: reactive) track quota limits detected in executor output. A reactive limit mark binds the account until its stated reset time (`validUntil` or `resetsAt`), even if that is hours away. The `pacer executor unblock` command removes manual blocks only; it does not clear or shorten reactive limit marks. When an executor is still excluded after unblock due to a quota limit, pacer reports the remaining exclusion reason and the account's `allow_paid` status.

## Accounts and usage sources

The `accounts` mapping names separate provider budgets. Claude and Codex accounts can use a `home` folder or link an Orca-managed account with `orca_account`; these settings are mutually exclusive. Runners select an account with an ID such as `codex#team` or `opencode#local`.

pacer reads usage itself: Claude Code's status line supplies its cache, Codex session logs supply rate limits, `arkcli` supplies supported quota readings, and OpenCode stats supply metered token totals. Reactive tracking records limit errors when measured usage is unavailable.

Orca-linked accounts use their own folders: pacer reads Codex session logs in the linked account's home and uses a separate Claude status-line cache for each linked Claude account. Without a Claude cache, usage remains unknown until data or a reactive limit mark is available. Orca's `account list` is never read for usage.

`usage_source: orca` is deprecated and ignored. Existing configurations still load and retain the setting, with a status warning: Claude and Codex use their native readers, and other account kinds use reactive tracking.

## Executor models and difficulty targets

`runners.<id>.model` sets the default. Optional `runners.<id>.models` entries
have `{id, tier, strengths?, tools?, context?}`. The tiers are `small`, `medium`,
`frontier` and `unknown`; names do not imply a tier. A nonempty allowed list must
contain the default. Saving a list without a default selects its first entry.
Executors without a list retain their default-model behavior.

```yaml
runners:
  codex:
    model: provider/fast
    models:
      - {id: provider/fast, tier: small}
      - {id: provider/deep, tier: frontier, tools: true, context: 128000}
dispatch:
  tierTargets:
    simple: small
    standard: medium
    complex: frontier
```

Model IDs above are placeholders; use IDs your executor serves. Setting
`dispatch.tierTargets` alone does not enable managed dispatch for plain delegates.

The shown `dispatch.tierTargets` values are the defaults, including when the mapping is
omitted. Targets may be `small`, `medium` or `frontier`, never `unknown`.
They must be nondecreasing from simple to complex: `simple ≤ standard ≤ complex`
in the order `small < medium < frontier`. Equal targets are allowed.

In **Settings → Dispatcher → Overview** (Model choice), preview the model each difficulty and
executor would use, then save the tier choices in place (updating the active
setup) or save as a new named setup. In **Settings → Dispatcher → Agents**,
pick an agent to see the models it declares, set each one's size, default and
on/off, and add models from its live listing (with a suggested size) or by id;
**Save changes** writes only the agents that changed in one revision-checked edit. Availability can change
before dispatch. See [executor models](executors.md#default-and-allowed-models)
for validation and [dispatch](dispatch.md#model-choice-by-difficulty) for fallback.

## Remote hosts

`hosts:` maps runner host aliases to SSH aliases and repository checkouts.
Remote runner IDs are `<agent>[#account]@<host>`, for example `codex@box` or
`codex#team@box`. Only `codex` and `claude-code` can run remotely; the planner
must stay local. `@local` normalizes to a local runner.

```yaml
hosts:
  box:
    ssh: box-ssh
    repos:
      github.com/example/project: ~/src/project
    max_tasks: 2
    accounts:
      team: {home: ~/.codex-team}
routing:
  - default: [codex@box, codex#team@box, codex]
```

Add this to a strategy with the corresponding top-level accounts. `ssh` is
required: an SSH alias that works with `BatchMode=yes`, containing only letters,
digits, `.`, `_`, `@` and `-`, without a leading `-`. Host aliases match
`[a-z0-9][a-z0-9-]*`; `local` is reserved. Repository keys are lower-case
`host/owner/repo` without `.git`, matching the local `origin`; every repository
used remotely needs a mapping. Paths may start with `~/`.

`max_tasks` accepts 1–16, defaulting to 2. Optional `accounts` declares host
folders; each non-default remote account needs `home` here, independently of
its local account folder. Unknown keys are errors. Remote runners require new
worktree placement. See [Remote runners over SSH](remote-hosts.md) for host
prerequisites, `bash -lc` execution, setup, transfer and failure recovery.

## Pacing and routing

### Plugin policy

The optional `plugins.policy.mode` controls what happens when an enabled policy plugin fails or returns an invalid decision. `open` is the default and lets the host continue using its ordinary validation and routing rules. `closed` refuses the affected policy decision; it also refuses while a granted, enabled policy plugin cannot load (its update needs a new grant, its manifest is unreadable or incompatible, or its folder is gone). Disable or remove such a plugin to stop the refusal. In `open` mode each ignored failure writes a `policy` warning to the activity log. A valid plugin veto is enforced in either mode. A policy may only restrict: a delegate amendment that chooses, changes or clears the executor, or moves placement anywhere but a new worktree, is treated as a failed decision. The policy status in the API, CLI, TUI and app shows this mode and the count of enabled policy plugins; reading status does not start them. Installed plugin grants and the policy protocol are described in [plugin-protocol.md](plugin-protocol.md).

```yaml
plugins:
  policy: {mode: closed}
```

Policies are `priority` (default), `even`, `burn-before-reset` and `cheapest-first`. Priority follows `order`, whose default is `[codex, cursor, grok, agy, opencode]` filtered to configured providers; `opencode` expands to OpenCode-routed candidates. Expiring capacity moves forward, ahead-of-pace usage moves back and unknown usage moves down one place. Other policies score pace, remaining capacity or usage tiers. The planner, unavailable CLIs and blocked/broken executors are excluded from routing.

`pacing.balance` defaults to `off`. `least-loaded` keeps the budget order but starts each task on the least-loaded executor within a band of equally acceptable candidates, sorting by tasks running over `max_tasks` (host limit or 1 when unset). Bands follow the policy order: uncertain fallbacks stay last, verdict tiers never mix (near-limit capacity ranks behind headroom), `accounts: fill` still uses one account before the next, and under `cheapest-first` metered executors never pass cheaper ones. A runner's `requestedExecutor` and a drain reservation always win over the reorder. `pacer route` and `dispatch.explain` show the same order the runner picks.

`planner_reserve` defaults to 15 percentage points (valid 0–99). `ahead_threshold` and `behind_threshold` default to 10 and -10 percentage points. Planner verdicts produce relaxed, normal, strict or emergency mode; see the [mode table](../README.md#how-it-works).

Two further settings govern scheduled native control certification, which spends the quota of the account it certifies. `planner_probe` is `ask` (default), `auto` or `off`: on `ask` nothing is probed until you answer the consent question in Dispatcher or through `dispatch.enforcement.consent`, and `off` disables scheduling without affecting manual verification. `planner_reserve_headroom` defaults to 25 percentage points (valid 0–99) and is a separate setting from `planner_reserve`: it is the measured headroom an account must still have before Pacer will spend any of it on a probe. It is checked when a probe is admitted; it is not a guarantee that a quota window cannot fall below it afterwards. Headroom that cannot be measured never satisfies it. An over-ceiling probe cost or repeated repository switching pauses scheduled probes for at least 24 hours, then scheduling retries when eligible; the daily probe ceiling still applies.

`planner_tier_fallback` is `on` (default) or `off`. When a task is `complex` (or a dispatch brief sets `min_tier`) and no ranked executor other than the planner declares a model at or above the target tier (`dispatch.tierTargets.complex`, `frontier` by default), Pacer ranks the planner's own runner first and runs the task there as a managed executor task. If every planner slot is busy, the task waits for one rather than running on an executor below its tier. It does this even when the planner is ahead of its weekly pace, and `planner_reserve_headroom` does not apply. Hard exclusions still do: a disabled, blocked, broken or uninstalled runner, or an exhausted budget with paid overflow off. Only declared tiers count, and an executor whose models have no declared tier never counts as qualified. A planner runner without a `models:` entry carrying `tier: frontier` never qualifies. Set it in Settings › Dispatcher › Agents on the planner's page (its models are editable) or with `runner.models.set`. Saving the planner's models also makes that model the planner runner's default, which Pacer passes (`--model`) to every managed task it runs on that runner; your own planner session is unaffected. `pacer status` adds a `Tier fallback:` line while it is in effect, and `pacer route <kind> --difficulty complex` shows the reason `planner tier fallback: no frontier executor available`.

The first matching `kinds` rule wins, otherwise `default` is used:

```yaml
routing:
  - kinds: [docs, tests]
    executors: [codex]
  - default: [codex]
```

Kinds: `boilerplate`, `tests`, `docs`, `rename`, `migration`, `feature`, `debug`, `refactor`, `performance`, `unfamiliar-code`, `research`. `pacer route docs --json` previews ranking and exclusions.

## Execution and classification

`execution.backend` is `auto` (default), `orca` or `direct`. `auto` and `direct` run agents under pacer's own supervisor, with pacer-owned worktrees for new placement. `orca` runs interactive Claude Code and Codex tasks (the default `execution.launch_mode`) as supervised Orca workers in pacer-launched terminals. Headless tasks, strict managed work, connection accounts and unsupported agents run directly; pacer also falls back to direct when Orca is unavailable or the terminal does not become idle. Claude terminals set `CLAUDE_CODE_SANDBOXED=1` (an undocumented Claude variable), so Claude skips its folder trust prompt and pacer edits no Claude configuration; the variable also lets the repository's `.claude/` permission settings apply without a prompt. If Claude ignores the variable, the trust prompt blocks the idle check and the task runs directly. See [executors](executors.md). Settings › This machine, the TUI and `pacer config set execution.backend orca|direct` change the saved choice. Unset and `auto` display as `direct`; `PACER_BACKEND` overrides the saved choice and is shown as its source. A save under that override updates the saved value but does not change the active backend while `PACER_BACKEND` is set.

`execution.worktree` is `child-of-current` (default), `new-child` or `current`; `base_branch` selects a base ref and implies `new-child` when worktree is omitted. New worktrees fetch and use the remote default branch tip unless `base_branch`, a brief `base`, or `worktree_base: head` explicitly selects another base. Automatic `child-of-current` placement in a local-only repository without origin preserves its HEAD base; explicit `worktree: new` or `worktree_base: default` still requires origin. A failed fetch never falls back to HEAD. Individual briefs use `worktree: current|new|auto` and an optional reason; safety checks can veto current placement. See [placement](executors.md#execution-and-review).

`execution.idle_after_min` defaults to 10: without output or file changes, the task becomes idle and emits an alert. `execution.idle_fail_min` defaults to 30: continued inactivity stops the task. Both accept whole minutes from 1 to 1440, and `idle_fail_min` must exceed `idle_after_min`.

`execution.transient_retry_min` defaults to 10: an interactive OpenCode session that keeps showing a transient provider retry (for example HTTP 524) without file changes for that long ends its attempt, and the task moves to the next executor. A rate-limit retry ends the attempt at once as a usage limit. It accepts whole minutes from 1 to 1440. The window survives the banner clearing and coming back; only a file change or commit resets it.

`execution.no_progress_min` defaults to 30: a running task that keeps producing output but makes no progress for that long (no file change, commit or outgoing message) is recorded as a `no_progress` liveness stall. Terminal output alone is not progress. It accepts whole minutes from 1 to 1440 and, when set, must exceed `idle_after_min`. Unset with `idle_after_min` of 30 or more, the window is one minute past `idle_after_min`, so a silent run is still handled as idle first. Runs whose worktree git pacer cannot read (including remote-host runs), runs a human is typing in, and conversations waiting at their prompt are not flagged as `no_progress`.

`messaging.liveness.nudge_in_modes` defaults to all four modes (`relaxed`, `normal`, `strict`, `emergency`): when a running executor is idle, stuck at a silent prompt, making no progress, in a message cycle, or has undelivered messages, pacer nudges it in those modes. Strict and emergency no longer suppress executor nudges by default (those modes exist to save the planner's budget). Unread human/external stalls also follow `nudge_in_modes`: in strict they escalate after `escalate_after_s` rather than immediately. When the task's executor account is exhausted or blocked (local marks), the broker escalates instead of nudging.

`messaging.liveness.caller_wake_after_s` defaults to 300: when a delegated task settles and its planner has not reviewed it, answered it or handed it to you for that long, pacer asks the planner itself. A planner session that is still open in an Orca terminal gets one line typed at its prompt, only while the pane is idle and the prompt is empty. Planners in other terminals, and sessions pacer cannot see, are reached through the planner hooks only. After `messaging.liveness.escalate_after_s` without a decision you are notified. `messaging.liveness.caller_wake_in_modes` defaults to `relaxed` and `normal`, so planners are not woken in `strict` or `emergency` unless you add those modes. Tasks you started yourself keep their own review item instead.

A delegated interactive session in phase `needs-input` with no unanswered `task.question` and no unanswered question message is a `silent_prompt` stall after `execution.idle_after_min`. The timer starts from the session-status / report timestamp (not terminal redraws). The broker delivers a nudge into the live terminal telling it to finish with `pacer report` or ask via pacer; it does not stop the run. Human conversation tasks (`delegate --interactive`), a human controlling the terminal, a pending real question, and pacer's own `testing` phase stay exempt.

Classification defaults to deterministic `rules`. Optional adapters are `ollama` (an OpenAI-compatible chat endpoint, default `http://127.0.0.1:1234/v1`) and `jev`. Decisions are `task_kind`, `difficulty`, `guard` and `result_check`; each can set `use` and `min_confidence` (default 0.6). Errors, timeouts and low confidence fall back to rules. Keep defaults unless you intend to configure and evaluate an adapter.

The three adapters run in the bundled `pacer-classify` plugin. The host keeps decision policy, shadowing and decision logs. Inspect its state with `pacer plugin list` or `pacer plugin doctor pacer-classify`. Disabling the plugin makes its adapters unavailable, including the rules adapter used for policy fallback; the host has no built-in classifier implementation.

Network requests use the selected adapter's captured destination and secret reference. The host resolves the key immediately before an authorized request; keys are not sent to the plugin. Changes to the effective adapter configuration retire the previous plugin generation before new calls use the replacement. Host-issued aliases preserve configured key names that cannot be represented directly by the plugin reference grammar; the alias map stays in the owning host call.

`classifier.timeout_ms` remains a positive finite call budget, including startup and queue time. Each network request additionally follows the plugin HTTP contract: its timeout must be a positive integer no greater than 120,000 ms. Fractional or larger network timeouts are rejected before network access, without rounding or clamping; normal decision-policy fallback then applies. This is a network-adapter limit introduced by the plugin boundary, not a restriction on pure rules classification or configuration parsing.

```yaml
classifier:
  default: rules
  log_state: trimmed
  shadow: []
  shadow_external: false
  bench: {redact: true}
```

`log_state` accepts `full`, `trimmed` or `none` (controls stored decision state). Optional model adapters can send briefs/reports to their configured endpoint; external shadow calls require explicit opt-in. The classifier benchmark command (`pacer bench`) was retired. See the [privacy details](../README.md#privacy).

## Named strategies

Save named YAML files under `~/.pacer/strategies/`. `pacer strategy list` and `pacer strategy show` inspect them; `pacer use <name>` switches, and `pacer use default` returns to `strategy.yaml`. `pacer strategy preview` can compare a draft before saving; consult `pacer --help` for the strategy commands. `PACER=off` is the session escape hatch for planner enforcement.

## Capacity, pause and executor settings

At most 3 local tasks run at once by default; further tasks wait in the queue. New local tasks also wait
while this machine is under pressure; running tasks are never stopped, paused or throttled. Remote hosts keep
their own `max_tasks`.

```yaml
execution:
  auto_clean: true                   # clean settled task worktrees after review/dismiss/resolve, at service startup and hourly
  local_max_tasks: 3                  # default; a whole number >= 1, or unlimited
  local_memory_pressure_limit: critical  # critical (default), warning or off
  local_load_limit: off               # default; or a 1-minute load average per CPU core, e.g. 3
  build_cache: true                   # default; share compiled Rust dependencies across tasks through sccache
  run_log_days: 7                     # default; prune settled tasks' run logs after this many days (0 = off)
  run_log_max: 200                    # default; keep run logs for at most this many settled tasks (0 = off)
```

- `execution.auto_clean` defaults to `true`. Set it to `false` to disable lifecycle cleanup and the service’s startup/hourly sweep. Automatic cleanup never forces removal: dirty/shared worktrees, running tasks, unanswered questions and local branches stay. Transferred remote branch copies are removed. Lifecycle cleanup records kept-worktree reasons in task activity; startup and hourly sweeps retry quietly. Cleanup failures do not fail review or dismissal; unreachable remote hosts are retried later. Manual `pacer clean` remains available. Change this setting with `pacer config set execution.auto_clean false`.
- `execution.local_max_tasks` is a hard cap shared by all local executors. Unset means 3; each
  task builds in its own worktree, so parallel tasks multiply build disk use and memory. `unlimited`
  removes the cap. A whole number of at least 1 caps local tasks; there is no upper ceiling, and
  existing numeric values keep their cap.
- `execution.build_cache` (default `true`) sets `RUSTC_WRAPPER` to `sccache` in executor environments
  when `sccache` is on the executor's `PATH` and no compiler wrapper is already set, so a new task reuses
  dependencies other tasks compiled. A `rustc-wrapper` in a cargo configuration file (the repository, its
  parents or `CARGO_HOME`) is also left alone. Install it with `brew install sccache` or `cargo install sccache`; its
  cache size is sccache's own (`SCCACHE_CACHE_SIZE`, 10 GB by default). pacer does not share one
  `CARGO_TARGET_DIR` across task worktrees: cargo decides freshness of a workspace crate from file times, so
  a checkout whose sources are older than another task's build would link that task's code.
- When a local task reaches a final state (`done`, `partial`, `failed`, `limit` or `stopped`), even before
  review, pacer deletes its build output: git-ignored, untracked `node_modules` folders and cargo `target`
  folders up to four levels deep. It then removes the worktree when nothing else is left in it (no uncommitted,
  untracked or other git-ignored files, such as a `.env`), HEAD is on a branch, no other unreviewed or active
  task uses it, no review is in progress and the task is not open for message turns (see
  [Execution and review](executors.md#execution-and-review)); the saved review diff and the branch the work is on (normally `pacer/<task-id>`) keep it,
  and a retry restores the checkout. A checkout an active retry reuses waits until that retry settles.
  `execution.auto_clean: false` turns this off as well. The service's startup and hourly sweep repeats it for
  tasks that settled without their runner (for example after a crash), and removes a worktree once its
  message window ends.
- `execution.run_log_days` and `execution.run_log_max` bound `~/.pacer/runs`: on the startup and hourly
  sweep, run files (logs, transcripts, session recordings) of settled tasks are pruned when the task settled
  more than `run_log_days` ago or is beyond the `run_log_max` most recently settled, whether or not it was
  reviewed. Each attempt's saved review diff stays. Queued, running and waiting tasks, and workflow steps
  whose review is in progress, keep everything. `0` turns a limit off.
- `execution.local_memory_pressure_limit` holds new local tasks while macOS memory pressure
  (`sysctl kern.memorystatus_vm_pressure_level`) is at or above the level: `critical` (default) or
  `warning`. `off` ignores memory pressure. On other systems, or when the reading fails, the guard
  stays open and Settings reports the signal as unavailable.
- `execution.local_load_limit` holds new local tasks while the 1-minute load average divided by the
  number of CPU cores is over the limit. It is `off` by default.

pacer samples memory pressure and load at most every 5 seconds. The service re-checks held tasks every
5 seconds, so they start once pressure or load eases even if no task finishes. The guard gates only fresh
starts: a running task that retries on another executor is not held. Executor rows report hard caps only;
the snapshot `machine` row and `config.get`'s `machine` field report the guard state.
Change the capacity settings with `pacer config set` (for example `pacer config set execution.local_max_tasks unlimited`)
or in **Settings → This machine**, which also shows the current memory pressure, load per core and
running count.

`execution.launch_mode` sets how delegated tasks start: `interactive` (the default) or
`headless`. A runner's own `session:` setting overrides it. With `execution.backend: orca`, interactive tasks run in Orca terminals and headless tasks run directly. Change it with
`pacer config set execution.launch_mode headless` or in
**Settings → This machine → Delegated task launch**. See [Launch mode](executors.md#launch-mode).
Tasks a workflow delegates to an executor always launch headless, whatever this setting or a runner's
`session:` says.
In the app, use **Settings → Executors → Parallel tasks** to set each executor’s limit,
and **Settings → This machine → Parallel tasks on this machine** for the shared local limit.
Remote host limits are under **Settings → Remote hosts**. The app explains when a machine
or host limit reduces an executor’s capacity and which limit holds a queued task.
`runners.<id>.max_tasks` limits one executor (1–16, default 1 locally or the
host's `max_tasks` remotely). A full executor is skipped; tasks wait in the queue
when their candidates are full. Queue rows report `reason`, `since` and `position`; capacity waits also report
`limit` (`executor`, `machine` or `host`) and the last checked `capacity` (`used`, `max`).
A full hard cap uses reason `no_slot`. A machine guard uses `machine_memory_pressure` or
`machine_load` with `limit: machine`, a `detail` such as `load 4.9/core over limit 3`, and the observed
values in `machine` (`memoryPressure`, `memoryPressureLimit`, `loadPerCore`, `loadLimit`).
The pump, runner exits and API reads drain eligible queued work.

`runners.<id>.enabled: false` disables an executor without removing its settings.
Use `runner.set` to edit enabled, model, max_tasks or rank; `runner.reorder` takes
a permutation of all non-planner executor ids. The planner cannot be disabled.

`runners.<id>.tools` lists the evidence tools that executor can drive: `browser`, `desktop` and `tui`.
A workflow step's `needs` is matched against this list, and this list is the only source for that match.
The step runs only on an executor whose tools include every need. When no enabled executor does,
the step is not run on another executor: its prompt tells the agent to report the missing surfaces
as unverified, and the run shows which tool was missing.

`PACER=off` disables planner pacing enforcement for a session (for example,
`PACER=off claude`). `pacer pause <duration>` (for example, `pacer pause 1h`) or
the tray menu's **Pause 1h** pauses new delegation; running tasks continue.
`pacer resume` ends the pause early. Durations use
whole minutes, hours or days, up to seven days. `mode.hold` can keep a mode until
the planner window resets, or an explicit future timestamp; `mode.release` ends it.

**Settings → This machine → Preferred terminal** chooses the app used by
**Open in terminal** and other local terminal actions. The choice is stored as
`terminal.open`; `auto` detects a terminal, including iTerm when macOS reports
`TERM_PROGRAM=iTerm.app`. Existing `terminal.app` choices
remain in effect until a preferred terminal is chosen. The CLI can also set a
custom argv template with `pacer config set terminal.open '<template with {cmd}>'`.
Automatic terminal opening tries Orca, the chosen terminal app, then tmux. On a
headless machine, operations return a copyable command with `opened: false`.
Notifications are stored in `settings.json`, default to `important`, and support
`off`, `important` and `all`.

## Task retention

`task_retention_days` is a top-level strategy setting (default `14`; `0` disables
retention). Set it with `pacer config set task_retention_days 30`. Once a day, the service archives terminal tasks that were reviewed or
dismissed and settled before that window. A recent review restarts the window.
Queued/running tasks, unreviewed tasks, and tasks with an existing local worktree
or a recorded remote worktree stay untouched. Legacy tasks without a known
settlement timestamp are kept conservatively.

`pacer tasks prune --dry-run` lists the files and destination, compressed bytes
saved, and bytes removed from the working set, without moving files. Omit
`--dry-run` to archive now. Logs are streamed through gzip; logs, briefs, bundles
and compatibility JSON move into
`$PACER_HOME/archive/YYYY-MM/<task-id>/` (private directories and files).
The month is the task's creation month in UTC.

Default task lists and snapshots exclude archives. `pacer tasks --all` includes
archived and current ordinary records. Workflow run step tasks stay omitted
unless `pacer tasks --include-run-steps` is also set. Engine-owned `orchestrate`
and `workflow-root` tasks stay omitted from lists either way. `pacer tasks <id>`
still shows any record, including a step, an engine-owned task, and its archive
location. `pacer tasks restore <id>` restores the artifacts,
including decompressed logs, and returns the task to default lists. Conflicting
files are never overwritten. Older binaries omit archived tasks because their
JSON compatibility files move into the archive; restore before rolling back if
those tasks must remain visible. Retention does not delete task history in SQLite.

## Per-project executor strategy

A project override defines the executors permitted to work on a repository, in
strict priority order. For example:

```sh
pacer project strategy set --repo "$HOME/projects/api" --executors cursor,codex
pacer project strategy set --repo "$HOME/projects/site" --executors codex
pacer route tests --repo "$HOME/projects/api"
pacer project strategy list
pacer project strategy show --repo "$HOME/projects/api" --json
pacer project strategy remove --repo "$HOME/projects/api"
```

The API project tries Cursor first, then Codex if eligible. The site project uses
only Codex. An explicit executor may select any allowed runner; it cannot bypass
the allowlist, including with `--force`. Disabled, unavailable, exhausted or busy
executors retain their existing eligibility and capacity checks. A classifier
hook may remove choices but cannot expand or reorder this list. Each run still
has a maximum of three attempts.

An override replaces global task-kind candidates and pacing order for that
repository. Repositories without an override keep the global strategy. Removing
an override restores that behavior; an empty list is rejected, with a pointer to
`pacer project strategy remove`.

Like `pacer delegate`, `pacer route` without `--repo` uses the repository in the
current directory, so its preview matches what delegating from there would do.
It does this only for a repository pacer already knows (one you delegated from,
added, or gave a policy); previewing never probes or registers a new repository.
Pass `--repo` to preview another repository.

Policies persist in `$PACER_HOME/project-strategies.json`, independently of named
strategies. Switching global strategies does not remove them. Executors are
stored with explicit agent, account and host identities, so changing a default
account cannot inherit another account's permission. A runner absent from the
active strategy is reported unavailable.

Repository identity follows its normalized origin, with linked worktrees sharing
the main checkout's policy. Clones with the same origin share the policy. A
repository without an origin uses its local identity; moving it or changing its
origin does not automatically migrate the policy. `list` includes orphaned
policies, which can be inspected or removed using the displayed repository key.

Edits take effect at the next attempt reservation, including queued tasks and
fallback attempts. They do not interrupt an already reserved attempt. Concurrent
edits return a conflict instead of overwriting changes; reload and review before
saving again. Invalid or unreadable policy data blocks new routing until repaired.

## Eligibility evidence

`allow_paid` is execution permission, separate from credit balance and quota observations. Routing preserves pacing or project order within the eligible and uncertain groups, and automatically permits labelled uncertain fallbacks after eligible choices. See [execution eligibility](executors.md#execution-eligibility-and-evidence).
