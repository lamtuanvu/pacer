# Intelligent work dispatch

Pacer can choose an executor and a concrete model for each work attempt, then record why it made that choice. An executor with a scoped work grant can delegate a child task back to Pacer. Pacer owns the child policy, workspace, admission, review, and history. Existing `task.delegate` calls remain available; `dispatch.submit` explicitly creates a managed work root.

Task labels derived from a brief strip Markdown, use the first sentence and shorten at a word boundary near 80 characters without leaving brackets open. An explicit full title supplied by the service stays complete; the layout clips it visually where needed. The execution goal remains unchanged.

## Start and inspect work

```sh
pacer dispatch preview --repo . --goal 'Investigate a rendering bug' --json
pacer dispatch submit --repo . --goal 'Fix the rendering bug' --allow-delegation --request-id bug-42 --json
pacer dispatch tree --id TASK_ID --json
pacer dispatch list --relation roots --state running --json
pacer dispatch events --id TASK_ID --after 0 --json
pacer dispatch wait --id TASK_ID --timeout 15 --json
pacer dispatch review --id TASK_ID --accept
pacer dispatch retry --id TASK_ID --request-id retry-1 --expect-rev REV --feedback 'Address the failed check'
pacer dispatch answer --id TASK_ID --request-id answer-1 --expect-rev REV --text 'Use the blue variant'
pacer dispatch enforcement --repo . --json
pacer dispatch probe --repo . --executor codex --json
```

`dispatch.preview` is read only. It uses cached observations and makes no reservation. `dispatch.submit` creates a root, and the runner evaluates eligibility again immediately before launch. The response, work tree, and timeline distinguish declared, requested, and observed model identity. An executor-default model stays unresolved until supported execution evidence identifies it.

The service owns periodic background work in a separate worker. When a task lock is busy, HTTP task mutations may return `conflict` promptly so request handling stays responsive. Read the latest task state before retrying the mutation, using its current revision where required. Required runner completion writes and cleanup after a definite input-delivery failure wait asynchronously for the lock: a successful runner result is preserved, and an undelivered answer or message does not leave an answer reservation or driving lease behind.

An executor may run `pacer dispatch child --goal '...' --request-id UNIQUE_ID` only while its attempt has a valid grant. The grant is short lived, bound to the attempt, and scoped to its descendants. Child work uses a separate worktree based on the parent worktree's current commit. The parent can use `dispatch wait`, `review`, `tree`, and `events` for its subtree. A parent cannot accept its own result through a grant. A parent can be accepted only after required children have been accepted. Stopping work stops its active descendants. Existing API and MCP task review/stop actions use the same work rules.

`dispatch.dependencies --id TASK_ID --depends-on CHILD_ID --expect-rev REV` sets same-root dependencies. A rejected dependency can be waived by the work owner with `dispatch waive --id TASK_ID --dependency CHILD_ID --reason '...' --expect-rev REV`. Both operations leave timeline evidence. `dispatch.review` uses the displayed revision; a competing change returns a conflict. The CLI fetches the latest revision when it is omitted. Direct API callers must supply `expect_rev`.

`dispatch.retry` and `dispatch.answer` requeue the same managed task and keep its root, parent, policy, worktree, dependencies and prior attempts. Use one stable `request-id` for each intended retry; replaying it does not launch a second attempt. An answer adds the question and answer to the brief and normally keeps the asking executor. Earlier independent reviews remain in attempt history. Managed work defaults to at most three cumulative attempts per task (`maxAttempts` is configurable); accepted, archived, expired or active work cannot be retried. A child may retry its own child through a valid grant, but cannot retry itself.

When a local executor wrapper dies without recording its exit, a pending stop waits for cleanup of surviving processes in its owned process group. For an attempt with a matching durable start intent (provider, attempt and run directory), uncertain process ownership keeps the stop pending for at most ten minutes. Once cleanup is confirmed, a deadline stop settles as failed and a user stop settles as stopped. The task retains an explicitly unverified exit receipt so retry or continuation can reuse the same task ID.

Local pending stops also handle interactive children in a separate PTY process group, provided their birth time is not earlier than the run and no later than the recorded child file’s modification time. Cleanup never signals older or unowned processes. The ten-minute cleanup deadline starts at the first durably recorded cleanup attempt, rather than the stop request, so legacy requests still get cleanup. A running wrapper always goes through the identity-checked stop path, even after that deadline. After ten minutes of cleanup, a local stop with uncertain wrapper state settles without further signalling (`failed` for a deadline, `stopped` otherwise), and its report says cleanup was not confirmed. A provably reused wrapper PID also settles without signalling. An unverified exit receipt is not proof that every executor process ended. Without a matching start intent, an ambiguous PID with no verified exit stays pending even after that deadline; supervision neither signals it as an orphan nor manufactures completion. A verified running wrapper can still receive an identity-checked stop, and a recorded exit can settle the attempt, without a start intent.

## Interactive lanes

```sh
pacer delegate --interactive --goal 'Build the feature end to end' --repo . --group feature-x --json
pacer delegate --interactive --goal 'Second lane, same feature' --repo . --group feature-x --json
pacer send TASK_ID "use approach B"
pacer send TASK_ID "use approach B" --force
```

`--interactive` runs a `pacer delegate` task with a live terminal instead of a one-shot run: it is routed and budgeted through the same choice ladder as any delegated task (`pacer dispatch preview`), and becomes eligible for `needs_input`, review and retry once it settles, same as a non-interactive task. Live answers and `pacer send` need an Orca-backed execution strategy (`execution.backend: orca`). On the direct backend a lane still runs, with the same terminal access ordinary interactive launches already have, and answers start a new attempt.

`--group NAME` nests every lane sharing that name under one Orca worktree, so they stay visible together in Orca's own UI. The group's parent worktree is created once per repository and group name and reused by later lanes; it is otherwise inert (no agent runs there). It lives while any lane worktree is nested under it. pacer removes a lane's worktree when the lane is stopped or settled and the worktree holds no work (no uncommitted changes, no commits beyond its base), and then removes the group parent once no lane is left under it. A lane still waiting for an answer keeps its worktree, even after four idle hours stop its worker. A lane with work keeps its worktree until review and `pacer clean`, which removes the empty parent the same way. [ADR 0014](decisions/0014-interactive-lanes.md) lists exactly when each removal happens. A lane that falls back to the direct backend leaves nothing in Orca.

`pacer send TASK_ID "<message>"` (op `task.send`, MCP `task_send`) delivers one message into an interactive lane's running agent, without starting a new attempt. It is recorded on the task's activity timeline. The lane's agent is launched in place of its terminal's shell, so the terminal ends when the agent exits and there is never a shell to type into. Before typing anything, pacer also checks that the lane's worker is still running and that its terminal still reports the lane's agent. If not, nothing is typed and the call fails as `unavailable`; answer or retry the task instead. A task without a live worker, or on a backend that cannot deliver live input (the direct backend), is also `unavailable`. A lane waiting on its question is refused as `conflict`: answer it with `pacer answer`, which delivers live and resumes supervision.

If another caller sent a message in the last 60 seconds, the call is refused as `conflict` with that caller's name; `--force` sends anyway and the takeover is recorded. A service client is identified by its instance: each app window, each pacer MCP server (one per connected planner) and any HTTP client that sends `X-Pacer-Client-Instance`. A client that sends no instance is identified by its `X-Pacer-Client` label. The CLI is identified by the terminal it runs in. So two app windows, two MCP planners or two planners in two terminals contend, while one planner never contends with itself. This is a cooperative lease between pacer's own callers, not a lock on Orca's own terminal UI: pacer cannot see a person who is typing directly in Orca's app.

When an interactive lane's executor calls `pacer ask`, its worker and terminal keep running and keep holding the executor's slot (an ordinary delegated task's worker stops there instead). `pacer answer`/`dispatch.answer` then delivers the answer into the same process and pacer resumes watching it, on every round: the worker moves to each answering attempt, so `pacer send` and the next answer find it there. pacer stops the worker and closes its terminal on `pacer stop`, when the task is reviewed or otherwise settled, when the answer goes to another executor, when the agent is no longer in its terminal (the answer then starts a fresh attempt), or after four hours without an answer. See [ADR 0014](decisions/0014-interactive-lanes.md).

A conversation started with `pacer session start` or the app's chat is routed and reviewed the same way, but stays on the direct backend, whose terminal the app streams. Only `--interactive` lanes run on Orca.

## Native subagent control

New managed work uses strict delegation enforcement. Pacer admits a local executor only after a canary has observed a native subagent call and its matching denied tool result for the selected account, CLI version, launch mode and repository. A missing or stale certificate queues the work with an exclusion reason. Conversation and interactive launches, remote hosts and Orca remain ineligible until their exact launch paths can be verified. Workflow executor tasks always [launch headless](executors.md#launch-mode), so they are checked against the headless launch. Existing managed tasks saved before strict enforcement retain their cooperative policy.

Open **Settings → Dispatcher → Overview → Native subagent control** or run `pacer dispatch enforcement --repo .` to inspect each executor. Inspection, manual probes and scheduled renewal always certify the headless launch, including for a runner configured as interactive, which is the default launch mode; strict work outside workflows on such a runner is still refused. `pacer dispatch probe --repo . --executor RUNNER` starts a background check that may use account quota; its response includes a job ID for `pacer api call job.get`. The app follows that job automatically. Connect that executor's native Pacer integration before probing. Claude Code currently has a certifying native tool-result observer. Codex, Cursor and permission-only adapters remain uncertified until a host-observed probe proves child startup was prevented. Project-level native control overrides are also left uncertified until they can be probed in the exact launch environment.

Certificates expire within 24 hours, so the service also renews them on a timer. Because a probe spends the quota of the account it certifies, it runs only with your consent: `pacing.planner_probe` is `ask` by default, and nothing is probed until you answer in Dispatcher or through `dispatch.enforcement.consent`; `auto` renews without asking and `off` disables scheduling while leaving manual verification available. This applies in every launch mode, including the interactive default, so `auto`, or `ask` with your consent, spends quota there too. Scheduling also stops short of probing when `pacing.planner_reserve_headroom` would be breached, when headroom cannot be measured, during failure backoff, past a daily ceiling, and when the runner is not listed in a routing rule. An over-ceiling probe cost or repeated repository switching pauses probing for at least 24 hours, then scheduling retries when eligible; the daily ceiling still applies. Dispatcher and `pacer doctor` show the consent state, the next eligible probe and the last measured cost; declining consent is a recorded answer, and probing turned off is a setting rather than a fault.

Strict executor attempts get an enforcement identity for the native guard. They get a separate child work grant only when delegation is allowed. The guard denies native subagent calls and reports the denial to the service through an operation limited to that attempt. It directs the executor to `dispatch.child`; Pacer selects and records an authorized child. This is admission-time control of supported native subagent tools. It cannot prevent an executor from starting another AI CLI or calling a provider API through an unrestricted shell.

## Model choice by difficulty

Set `difficulty: simple|standard|complex` in a delegate brief, or pass
`pacer delegate --difficulty <value>`. Release A still accepts an omitted
difficulty, uses `standard`, and reports `difficulty_missing`. Model choice is
active whenever an executor declares `runners.<id>.models`.

`dispatch.tierTargets` defaults to `simple → small`, `standard → medium`, and
`complex → frontier`. A mandatory `minTier` can raise the target. Managed dispatch
tries the target tier first, then higher tiers in order, then `unknown` as a
compatibility fallback. It evaluates the complete ladder within each bucket
before moving up. Thus a qualifying target-tier model in a later step wins over
a higher-tier model in an earlier step. Hard requirements, eligibility, quota,
reserve and capacity gates still apply. Unknown tiers cannot satisfy `minTier`.
The choice records `target-match`, `upward-fallback` or `unknown-tier-fallback`.
Tiers express declared capability, not a price guarantee; ranking factors still
choose within the bucket and step.

Plain delegation first routes to an executor, then selects among that executor's
models. Difficulty never reroutes it. If no declared rated model meets the target,
it uses that executor's default and records `tierReason: executor-fixed-below-target`
(the stored attempt field is `tier.reason`). It does not fail just because the
target cannot be met. An executor without declared models keeps its default and
normally records no tier. An explicit brief `model` or `--model` pin records
`explicit-override`; managed dispatch still applies hard requirements and never
silently substitutes a different model for a pin.

Plain delegate attempts store the selected model in `attempts[].model` and choice
metadata in `attempts[].tier`: `requestedDifficulty`, `difficultySource`,
`effectiveDifficulty`, `targetTier`, `selectedTier` and `reason`. This preserves
why each attempt chose its model across retries. Selected identity is not evidence
of the actual model used; actual identity remains unknown without executor evidence.
Managed work also retains the tier choice in its decision history.

## Agents and their models (Settings → Dispatcher → Agents)

**Settings → Dispatcher** has three tabs. **Overview** opens at
`#/settings/dispatcher`, **Agents** at `#/settings/agents` (optionally with
`?agent=<runner id>`), and **Who can run what** at `#/settings/rules`.
Saved profiles live on **Who can run what**. Old `#/settings/profiles` links open that page. The former Agents, Accounts and Model matrix pages are
the Agents tab now; their old links (`#/settings/executors`, `#/settings/accounts`,
`#/settings/models`) redirect there and keep the selected agent.

The Agents tab lists the planner and the executors (in priority order) beside the
selected agent's details: usage, account and sign-in, where it runs and its test
task, and its models. **Refresh** re-reads that agent's model listing
(`executor.models.available` with `refresh: true`, once) and its usage
(`limits.refresh`); **Refresh all** does the same for every agent.

In **Who can run what**, use **+** beside a ready agent to add it to the list,
then **Save lists**. An earlier failed test stays visible in the agent's
details. **Fix** opens those details when the agent is off or cannot take work.

The **Models** table lists the models the agent declares in
`runners.<id>.models`: each row has a size (Small, Medium, Frontier, or none set:
Unrated), a Default choice, an On switch and Remove. **Add a model** is a combobox:
it offers the agent's live listing (with context, tools and a size suggested from
the listed price), or for Claude Code the aliases `opus`, `sonnet`, `haiku` and
pinned ids; any other id can be typed. A picked model is added with its suggested
size. A model turned off or removed is saved as undeclared, so it returns to the
pick list. The planner's models are editable; they only matter through the tier
fallback, whose switch (`pacing.planner_tier_fallback`) sits on the planner's page.

Decisions kept from the redesign:

- **Off is removed on save.** Strategy files have no "declared but off" state, so a
  model you turn off is saved as undeclared: after Save it leaves the table and
  returns to the pick list. Remove does the same immediately in the draft.
- **No automatic test task after a model save.** Run the test task from the
  agent's Runs on card when you want to confirm a new model.
- **No coverage cards, Takes column, or Price and Context columns.** The size of each
  model says which difficulties it can take; the listing's context, tools and
  price-based size suggestion appear in the Add a model pick list instead.

An agent with a default model but no declared models says "uses <model> for every
task"; the first model you add keeps that default as a row, so it is never
replaced silently. A size can be set back to Unrated. A model the agent's provider
no longer offers has **Replace…**, which swaps in another model and keeps its size
and default. An id that is already on the agent is listed as "Already added" and
cannot be added twice; with nothing highlighted, Enter adds exactly what you typed.
Accounts that no agent uses are listed under **Accounts without an agent**, with
their usage, sign-in and an **Add as agent** link. **Find an agent** filters the list.

Links that name one agent (`?agent=<runner id>`) open it: the command palette,
Needs you, the Settings overview readiness rows, and `ui.open` actions that carry an
`agent` parameter. The desktop app's native deep links accept no query string, so
a native notification about an executor opens Dispatcher › Agents without
selecting that agent.

Models and the agent's limits (Tasks at once, Priority) share one page draft and
one save bar. Saving writes the changed agents' models in one revision-checked
**`runner.models.set_many`** edit, preserving each declared model's strengths,
tools and context, then the limits with **`runner.settings.save`** against the
revision that edit returned. **Takes work** applies at once from the saved
settings and keeps the draft. The page's other immediate writes (the planner tier
fallback, the account policy, Add account) move the strategy revision too; a limits
draft whose saved order and limits are unchanged rebases onto the new revision
instead of reporting a conflict, while a real change to them elsewhere still
conflicts. A save whose response was lost is confirmed against what the service
holds, for models as for limits. Choosing another agent keeps the draft. On a clean
page, models reload when settings change elsewhere; with unsaved edits the page
keeps them and asks you to Discard only when the loaded models actually differ,
while an unrelated refresh with identical models is adopted silently (also when a
save meets a revision moved by another write with unchanged models: it retries
once). Coverage follows `dispatch.tierTargets`; when your draft would give an
executor a model at the complex target while none had one, the page says it frees
the planner.

## Configure the choice ladder

In the app, open **Settings → Dispatcher**. **Overview** starts with **Right now**: one sentence on where simple, standard and complex work goes (for example, complex tasks going to the planner through the tier fallback, which covers complex tasks only), what that costs, and one action that opens the right agent. Only agents in the default list count; an agent outside it is marked in the table. Below it, the difficulty strip shows the size each difficulty needs and the agents that can take it; **Model size for each difficulty** sets the tier targets (harder tasks never get a smaller model); **Agents and models** lists each agent's declared models and sizes and the model it would run for each difficulty, with filters and Refresh all. **Try a task** opens the read-only route explanation. Sizes are what you declared; Pacer never guesses one.

**Who can run what** starts with the active profile, the readiness of every agent in the saved default list, and the planner’s weekly usage when available. A repository’s own list wins, followed by the first matching task-kind list, then the default list. Repositories with the same order share a row. Choose a repository to edit its list individually. Repository lists keep their configured order. For profile lists, the pacing policy ranks eligible agents before the choice method considers model fit and capacity. The planner normally stays out of delegated work and can enter through the complex-task model-tier fallback.

Edit the profile lists, pacing policy and reserve in one draft. **Save to** applies those edits. **Save as new profile** saves a copy and leaves the current profile active. Use a new profile for capacity-step changes. **Switch profile** compares a saved profile inline before switching. Running tasks keep their agent and repository lists persist. **Try a task** shows the selected list and the service’s decision without starting a task.

Older Settings → Routing and Settings → Strategies links open Dispatcher. Any local executor holding a valid work grant can ask Pacer to delegate child work; the configured planner is the default for new sessions.

```yaml
planner: claude-code
accounts:
  claude-code: {kind: claude}
  codex: {kind: codex}
runners:
  codex:
    models:
      - id: provider/fast
        tier: small
        strengths: [simple-edits]
      - id: provider/deep
        tier: frontier
        strengths: [debug, architecture]
        tools: true
        context: 128000
dispatch:
  engine: ladder
  timeoutMs: 1000
  reservePct: 0
  comfortablePct: 20
  steps:
    - id: specialist
      match: {kind: architecture}
      candidates: {models: [provider/deep]}
      require: {minTier: medium, tools: true}
      capacity: comfortable
      rank: [task-fit, spare-capacity]
    - id: another-capable-model-with-headroom
      capacity: comfortable
      rank: [task-fit, spare-capacity]
    - id: usable-fallback
      capacity: usable
      rank: [task-fit, spare-capacity]
  onNoMatch: queue
  learning: {enabled: false, minSamples: 20, maxAgeDays: 90}
  discovery: {enabled: false, runners: [], models: []}
```

Within each tier bucket, steps are evaluated in order; the first step with qualifying choices wins. Requirements remain mandatory at every step. Within a step, factors are compared in the listed order, then by stable candidate ID. Available factors are `task-fit`, `spare-capacity`, `burn-before-reset`, `cheapest-first`, and `preference`. Unknown prices or quota readings are not treated as zero or as unlimited capacity. `comfortable` requires fresh health and enough measured headroom; `usable` needs positive headroom. A step with `capacity: unknown` explicitly permits uncertain capacity but still honors hard exhaustion and requirements. A pin to one exact model never silently changes to another.

Tier and strength tags are user declarations. Pacer does not infer a tier from a model name. An observed model list is a suggestion by default. To allow specific newly observed IDs, set `discovery.enabled: true` and list both permitted runners and exact model IDs. These models enter with unknown tier and strengths until explicitly declared, so discovery cannot satisfy a minimum-tier requirement by claiming one.

`dispatch.models` shows declared/allowed and advertised choices. `dispatch.refresh` asks observation adapters for bounded model, capability, usage, health, and actual-model readings; the service periodically refreshes them with backoff. Unsupported readings remain unknown. Adapter responses are normalized before the decision engine sees them. An enabled plugin may provide `observation.observe`; a configured `engine: plugin:PLUGIN_ID` may provide `decision.decide`. `engineFallback: ladder` enables an explicit local fallback; the default is to queue if the configured engine fails or times out. Plugins recommend or observe; Pacer still authorizes and launches work.

Learning is opt in. Accepted/rejected reviews are grouped by task kind, difficulty, runner settings, and observed actual model. Only independently reviewed attempts with a known actual identity and matching immutable settings can affect a candidate after at least 20 comparable reviews within `maxAgeDays`. Unknown identity and missing usage remain unknown. `dispatch.analytics` reports counts, outcomes, confidence interval, duration, and available usage readings. `dispatch learning-reset --repo .` resets derived evidence for a repository; add `--exclude` to keep that repository out of learning. History and task results remain intact. This is an advisory ranking signal, not proof of model quality.

## Explain a route

`dispatch.explain` (and `pacer route --explain --repo . --goal 'Fix the login bug' [--kind debug] [--executor codex] --json`) answers "where would this go?" without doing anything. It reuses the same ranking, candidate and ladder code as `dispatch.preview` and the runner, to model the applicable delegation path.

It is read only: it starts nothing, reserves nothing, writes nothing, publishes no event and spawns no agent. It never calls the model classifier (the kind is detected with the rules classifier when you give none), never starts a plugin (a plugin decision engine is used only if its plugin is already running; otherwise the ladder is used and `engine.fallback` says `engine_not_running`), and reads the task store through a read-only connection. It is refused for executor sessions.

Params: `repo`, `goal`, and optionally `via` (`delegate`, the default, explains `task.delegate` executor ranking; `dispatch` explains the `dispatch.submit`/`dispatch.child` ladder), `interactionMode` (ranking only), `allowDelegation` (ladder only), `kind`, `executor` (a preference for this task only), `model`, `requirements`, `preferences`, `delegationEnforcement`, `difficulty` and `strategyDraft` (an unsaved draft, as `strategy.preview` takes it). Errors: `invalid_input`, `unknown_executor`, `too_large`, `not_allowed`.

The optional `via` input selects the submission entry point, independently of whether the strategy has a `dispatch` block. `via: "delegate"` (the default, matching the current CLI route-to-delegate flow) explains `task.delegate` using `rankExecutors`, with ranking reasons and executor fallbacks. `via: "dispatch"` explains `dispatch.submit` / `dispatch.child` with the managed ladder and configured plugin engines; an absent dispatch block uses the built-in ladder defaults. CLI callers can select `--via dispatch` or `--via delegate`; API callers should pass the entry point they will submit through. The default keeps existing callers valid.

Ranked explanations do not apply model inventory, ladder capacity thresholds or managed native-control enforcement; `step` is null and the model is unresolved (`executor-default`). Supplied requirements, preferences, model and difficulty are reported as `ranked_inputs_ignored` uncertainty. `interactionMode: "conversation"` includes the planner in delegate ranking, matching the runner; managed dispatch includes it when `allowDelegation: true`. Ranked `strategy.source` is `project` for a project executor policy, otherwise `strategy`; ladder source is `strategy` for an explicit dispatch block and `built-in` for default steps, including in a draft. The preview uses cached status, slot usage and host reachability without starting executors or reserving capacity.

Result: `outcome` is `select`, `queue`, `fail` or `override`. `override` means your requested executor was chosen. If it is blocked or its budget is used up the outcome is `fail`; if it is unavailable for another reason, the ranked or ladder pick is returned with an `override_unavailable` reason. `reasons`, `fallbacks[].reason` and `uncertainty` are `{code, outcome, subject?, facts, text}`; clients show their own copy for `code` and `facts`, and `text` is plain English for the CLI. A new code is an additive change; clients show generic copy for codes they do not know.

`planner` is `unknown` (`planner_not_measured`, or `planner_is_executor`) until a planner adapter reports tokens. `window` carries the planner account's current usage and pace from the cached status; it is not a projection.

The explanation does not model admission-time factors, and names them in `uncertainty`: capacity reserved by running work (`reserved_capacity`), configured classifier hooks (`admission_hooks`) and locks taken after you looked. When no `kind` is given and the classifier plugin is disabled, fails or its configuration is invalid, the kind is `unknown` and `uncertainty` carries `classifier_unavailable` with the error code. It also marks `enforcement_unverified` when the native-control version has not been checked in this process, and `cached_preview` always. `revision` is the same for two calls over the same facts.

Known differences from the admission stage: capacity reserved by running work is reported in `uncertainty` and not subtracted from headroom; a busy non-reentrant plugin engine is not detected (only a `ready` plugin is called); a requested executor outside the project's executor policy is not refused here; a slot-full requested executor returns `queue`.

Reason codes: `rank_match`, `no_executor_ranked`, `step_match`, `capacity_comfortable`, `capacity_usable`, `capacity_unknown`, `override`, `planner_account`, `runner_disabled`, `not_configured`, `blocked_by_user`, `quota_exhausted`, `not_installed`, `signed_out`, `unavailable`, `ineligible`, `runner_unhealthy`, `requirements_not_met`, `pinned_to_other_model`, `executor_busy`, `machine_busy`, `host_unreachable`, `host_reachability_unknown`, `host_paused`, `repo_not_on_host`, `needs_new_worktree`, `local_grant_required`, `enforcement_uncertified`, `other_exclusion`, `step_kind_mismatch`, `step_no_candidates`, `no_step_matched`, `paused`, `engine_failed`, `override_unavailable`, `planner_not_measured`, `too_few_samples`, `planner_is_executor`, `cached_preview`, `capacity_unmeasured`, `default_model_unresolved`, `enforcement_unverified`, `engine_not_running`, `learning_unavailable`, `tasks_unavailable`, `reserved_capacity`, `admission_hooks`, `ranked_inputs_ignored`, `classifier_unavailable`.

## Import a GitHub issue

`issue.import` and `issue.search` let a client start a task from a GitHub issue (the New task composer's "From an issue" option). Both are read only: they start, reserve and write nothing, and they are refused for executor sessions.

- `issue.import` params: `repo`, the key of a repository pacer already knows (`repo.list`), and `issue`, a number (`"217"` or `"#217"`) or an issue URL in that repository. Result: `repo`, `github` (`owner/name`), `number`, `title`, `body`, `labels` (names), `url`, `state` (`open` or `closed`) and `truncated: {title, body}`.
- `issue.search` params: `repo`, `query` (GitHub search syntax), and optionally `state` (`open` by default, `closed` or `all`) and `limit` (1–50, default 20). Result: `repo`, `github` and `issues`, each with `number`, `title`, `labels`, `url` and `state`, but no body. A query with a `repo:`, `org:` or `user:` qualifier is refused (`invalid_input`). Identical searches within 30 s share one `gh` call, including one still running, and failures are not cached. At most two `gh` processes run at once and up to eight more wait; further calls fail at once with `unavailable` (`gh_failed`).

The GitHub repository comes from the checkout's `origin` remote, never from the request; a URL for another repository is refused, and anything gh returns that is not this repository's issue (another repository's item, a pull request, a moved issue) is refused or dropped from search results. pacer calls `gh issue view` or `gh issue list` with an argument vector and the user's own `gh` login. It never reads, stores or sends the token. `gh` gets only the environment it needs (home, path, locale, `XDG_*`, proxy and certificate settings, `GH_TOKEN`, `GITHUB_TOKEN`, `GH_CONFIG_DIR`); pacer's own tokens and endpoint keys are not passed. Its output is capped at 4 MiB while it is read.

Issue text is untrusted. It is returned as plain text: control characters, invisible format characters (bidirectional overrides, zero-width and tag characters) and variation selectors are removed, HTML comments and link reference definitions (Markdown a rendered preview does not show) are removed from the body, the title is cut to 300 characters and the body to 64 KiB of UTF-8, and `truncated` says when that happened. Clients render it as text, and the user confirms the request before it becomes a task.

Errors carry `data.reason` over HTTP:

| Reason | Code | When |
|---|---|---|
| `gh_missing` | `unavailable` (503) | `gh` is not on the service's `PATH` |
| `gh_unauthenticated` | `not_allowed` (403) | `gh` is not signed in to github.com |
| `rate_limited` | `rate_limited` (429) | GitHub's rate limit was reached |
| `not_github` | `invalid_input` (400) | the `origin` remote is not a github.com repository |
| `unknown_repo` | `invalid_input` (400) | `repo` is not a registered repository key |
| `repo_mismatch` | `invalid_input` (400) | the issue URL names another repository |
| `repo_not_found` | `not_found` (404) | the repository is missing or not visible to the `gh` login |
| `issue_not_found` | `not_found` (404) | the issue does not exist or is a pull request (also `invalid_input` for a malformed reference) |
| `gh_failed` | `unavailable` (503) | `gh` timed out, failed otherwise or returned unexpected output |

## History and limits

`dispatch.list` pages work roots, child work, or all work by status; the app shows these filters in Tasks. `dispatch.tree` returns the bounded work subtree, per-attempt decisions, requested and observed models, reviews, dependencies, and measured/unknown totals. Queued time across attempts, execution time, dependency wait, capacity wait and parent time waiting for children are shown separately. Open wait intervals are provisional. Account usage is grouped by account, quota window and reset epoch; overlapping parent and child observation intervals are merged before reporting observed percentage movement. It is a shared-account reading, not usage attributed solely to this work. Missing or stale readings remain unknown. `dispatch.events` returns at most 500 ordered events and a monotonic `next` cursor plus `hasMore`; keep requesting while `hasMore` is true, even when a scoped page contains no visible events. The app's Work panel and TUI use the same service data. Work event and decision rows are retained with the local service state; task archival can leave an `Archived work` lineage placeholder. There is no automatic work-history pruning in this version.

Root delegation limits default to depth 3, 20 descendants, and four concurrent tasks. Children inherit hard requirements and can narrow those limits; they cannot broaden an ancestor's permissions. A child request is rejected when it cannot make progress because its parent and other running work occupy the eligible slots. Remote executors do not yet carry scoped child grants, so delegated planners run locally. Model-list and exact-model evidence varies by provider; unknown facts are shown explicitly.

## Token accounting

Pacer records how many tokens each attempt used, next to the quota percentage it already tracks. Tokens describe work volume; they are not a cost, and different providers' counts are not comparable. Pacer never converts one into the other.

After an attempt ends, an extractor for its executor reads the run log pacer already wrote and keeps only numeric usage fields. Prompt text, output text, tool paths and keys are never copied. Each attempt gets a coverage label:

| Coverage | Meaning |
| --- | --- |
| `measured` | The executor reported input and output usage for the whole run. |
| `partial` | A total without a breakdown, or usage up to the point the run was killed. Treat it as a lower bound. |
| `unknown` | The log was empty, unreadable, malformed or from an executor that reports no usage. Never shown as zero. |

Extractors in this release:

- **Codex** (`partial`): the `tokens used` total that Codex prints as the last output of a run. Only that final trailer counts, and it is marked self-reported because stdout text can be written by repository code.
- **Claude Code** (`measured`): the `usage` on the final `result` event of its `stream-json` output. A run that ended without one keeps the usage of the assistant messages seen so far, as `partial`. Pacer replaces the raw stream with its result text when it writes the log, so it keeps the numeric usage in a `usage.jsonl` file beside the run. Claude history from before this release, and remote Claude runs (plain text), stay `unknown`.
- Other executors are `unknown` until their output can be read.

`total` is the provider's own total, or input plus output when the provider splits them. Cache reads and cache writes are stored separately and left out of `total`. Counts that are negative, fractional or above 10⁹ are rejected and the attempt is recorded as `unknown`.

The numbers are stored with the attempt and indexed in the `attempt_usage` table of the task database. After its listener starts, the service fills the index for existing history from logs (gzipped archives included) in a separate maintenance process. That process also runs daily retention, and a service starts at most one maintenance process at a time. It stops with the service. Historical totals can fill in after sign-in; the backfill never edits task files, task records or logs, and running it again changes nothing.

Temporary SQLite writer contention is retried up to three times after the initial backfill attempt, with asynchronous backoff. Each database operation retains its bounded SQLite busy timeout. Other errors, or exhausted retries, are reported in `pacer service logs`; maintenance is attempted again on the next daily run or service start. An error in historical maintenance does not prevent the service from accepting sign-in requests. This does not make ordinary task mutations immune to writer contention or remove the need for sufficient system resources.

### Roll-up

Each attempt belongs to exactly one work node, so totals never count an attempt twice and a parent's total is never added on top of its children's. `totals.tokens` on a work tree sums every node's attempts into `total`, `input`, `cacheRead`, `cacheWrite` and `output`, with `measuredAttempts`, `partialAttempts` and `unknownAttempts`. `lowerBound` is true whenever any attempt is `partial` or `unknown`, so show the number as "at least". Numeric sums remain unchanged for compatibility: unreported fields add nothing. The additive `reported` object has `input`, `output`, `cacheRead` and `cacheWrite` booleans, each true only if at least one attempt supplied a non-null count for that field. A reported zero is a measured count; a false flag means the field was not reported, even when its numeric sum is zero. Clients should omit those fields or label them "Not reported". The additive companion `complete` object has the same four field flags, true only when every attempt supplied that field (all false for an empty roll-up). If `reported` is true but `complete` is false, the sum is a lower bound for that field: Session Details shows "≥ N" and "Some attempts did not report this field." Complete fields remain exact. Session Details shows only the total and partial note when `lowerBound` is true.

`byExecutor` groups the same sums and per-field `reported` and `complete` flags by agent, account and model, largest first. Task detail returns the same block as `tokens` for that task, and each attempt carries `tokens`. An attempt whose task record has no tokens (backfilled history) takes them from the `attempt_usage` index, so every view shows the same numbers. A node whose task record can no longer be read keeps its index rows, or counts as one `unknown` attempt. `planner` and `decision` report `coverage: "unknown"` until planner attribution exists.

### Insights

`insights.summary { from, to, repo?, bucket }` (Unix seconds, `to` exclusive, `bucket` is `day` or `week`) answers where the work and tokens went. It reads the `attempt_usage` index and the task store; it needs only the normal read scope and never writes. The app shows it on the Insights screen (Today, 7 days or 30 days).

Definitions, so every client counts the same way:

- **Root task:** a work node with no parent, or a task with no work node.
- **Handled in a period:** the root task's first settle falls in the period. `settledAt` is overwritten when a task settles again, so the first settle is kept in `task_first_settle`. Older history is filled on service start from `settledAt`, or from the first attempt's end for tasks with several attempts. A later retry never counts the task again.
- **Subtasks, attempts, retries:** descendants of the handled roots, their attempts, and attempts beyond the first on any task (`retryAttempts`).
- **Accepted first try:** the root was accepted at review, and no task in its tree needed a second attempt. The rate is over reviewed roots; with none reviewed it is `null`, not 0.
- **Tokens:** attempts that ended in the period, with `measured`/`partial`/`unknown` counts and `lowerBound`. Cache tokens are kept out of `total`.
- **Spread:** per agent, root tasks, tasks, subtasks, attempts, tokens, `share` (of this period's tokens; `null` when there are none), tokens per task and acceptance rate (accepted over reviewed attempts).
- **Also returned:** a series per bucket by agent, task kinds by agent, the ladder step that picked each attempt (`ladder`: step 1 capable model with spare capacity, step 2 usable fallback because the pick was uncertain or other executors were busy; steps P, kept on the planner, and Q, queued, are not recorded yet and never appear), the raw routing rules (`rules`), the tokens spent on retry attempts (`retryTokens`), skip reasons, and the same headline figures for the previous period of equal length (`previous`).
- **Buckets:** days and weeks are aligned to the Unix epoch in UTC (weeks start on Thursday), not to a local calendar. A task reopened before first-settle tracking existed has no recorded first settle, so its later settle counts as its first.
- **Planner:** `planner` and `decision` report `coverage: "unknown"` and `ranOutsidePlanner` is `null` until planner attribution exists. Shares and the executor split never depend on it, and token volumes are never presented as savings or cost.
