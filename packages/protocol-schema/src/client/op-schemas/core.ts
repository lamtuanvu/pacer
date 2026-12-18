import { schema, type OpSchema } from "./types";
import { modelDeclarationSchema, previewInputSchema, tierTargetsSchema } from "../../dispatch/types";
import { taskIdText } from "../../plugin/ui-schema";
import { KINDS } from "../../shared/kinds";
import { ACTIVITY_KINDS } from "../params/activity-types";
import { CLIENT_KINDS, NOTIFICATION_ALERTS, NOTIFICATION_PERMISSIONS } from "../params/clients-registry";
import { AGENTS } from "../params/config-agent-id";
import { parseRunnerId } from "../params/config-runner-id";
import { CONFIG_KEYS } from "../params/core-config";
import { filesSearchInputSchema } from "../params/core-files-search";
import { issueImportParams, issueSearchParams } from "../params/core-issue-import";
import { NOTIFICATION_SOUNDS } from "../params/core-notify";
import { explainInputSchema } from "../params/dispatch-explain-input";
import { workOptionsSchema } from "../params/dispatch-work";
import { insightsInputSchema } from "../params/insights-summary";
import { delegateParams, delegateShape, validBaseShape } from "../params/tasks-api";
import { z } from "zod";

const expect_rev = z.number().int().positive().optional();

const pluginId = z.string().regex(/^[a-z0-9][a-z0-9-]{1,63}$/);

export const id = z.string().min(1).max(128);

const uiId = z.string().regex(/^[a-z0-9][a-z0-9-]{0,31}$/);

const uiSurface = z.enum(["activity", "panelTab", "status"]);

const uiContext = z.object({ route: z.enum(["start", "overview", "review", "sessions", "terminal", "settings", "hosts", "add-executor", "setup"]), taskId: taskIdText.optional(), theme: z.enum(["light", "dark"]) });

const agent = z.enum(["claude-code", "codex", "cursor", "opencode"]);

const level = z.enum(["off", "important", "all"]);

const sound = z.enum(NOTIFICATION_SOUNDS);

export const draft = z.object({from: id, set: z.record(z.string(), z.json()).optional(), unset: z.array(z.string()).optional(), description: z.string().optional()});

const endpointModel = z.object({id: z.string().min(1), name: z.string().optional(), context: z.number().int().positive(), output: z.number().int().positive(), tools: z.boolean()});

const endpointFields = {
  base_url: z.url().refine(value => /^https?:\/\//.test(value), "base URL must be HTTP(S)"),
  key_source: z.enum(["keychain", "file", "env", "none"]),
  key: z.string().optional(), env_var: z.string().regex(/^[A-Za-z_][A-Za-z0-9_]*$/).optional(),
  models: z.array(endpointModel).min(1), usage: z.enum(["quota", "metered", "unmetered"]),
  weekly_tokens: z.number().int().positive().optional(), quota_source: z.string().min(1).optional(), test: z.boolean().optional(),
};

const endpointEdit = z.object({name: id, ...endpointFields}).partial().required({name: true});

const setupGroup = z.enum(["signed_in", "local", "catalog"]);

const opencodeProvider = z.string().regex(/^[a-z0-9][a-z0-9._-]*$/);

/** An executor that refers to a provider OpenCode is already signed in to; pacer never stores its key. */
const opencodeAccount = z.object({kind: z.literal("endpoint"), source: z.literal("opencode"), provider: opencodeProvider, model: z.string().min(1),
  name: id.regex(/^[a-z0-9][a-z0-9-]*$/).optional(), cap_usd: z.number().positive().optional(), usage: z.enum(["quota", "metered", "unmetered"]).optional(), test: z.boolean().optional()});

export const interactive = z.object({
  interactive: z.enum(["account-add", "account-add-orca", "runner-add", "init"]),
  worktree: z.string().min(1).max(4096).optional(),
  request_id: z.uuid().optional(),
});

export const coreOps = {
  "snapshot.get": schema({ description: "Read the complete current v3 snapshot, counts, attention and activity, with its event sequence.", params: z.object({ repo: z.string().min(1).max(4096).optional() }) }),
  "api.list": schema({ description: "Discover operations by optional name prefix and case-insensitive name/description search; parameter schemas are omitted.", params: z.object({ prefix: z.string().max(128).optional(), search: z.string().max(256).optional() }) }),
  "api.describe": schema({ description: "Describe one operation and its JSON parameter schema; semantic validation also runs when called.", params: z.object({ name: z.string().min(1).max(128) }) }),
  "project.strategy.list": schema({ description: "List repository executor overrides, including policies for absent checkouts.", params: z.object({}) }),
  "project.strategy.get": schema({ description: "Read a repository executor override and revision; null executors inherit global routing.", params: z.object({ repo: z.string().min(1).max(4096) }) }),
  "project.strategy.set": schema({ description: "Set an ordered repository executor allowlist. Requires the current revision (0 for a new policy).", params: z.object({ repo: z.string().min(1).max(4096), executors: z.array(id).min(1), expect_rev: z.number().int().nonnegative().safe() }) }),
  "project.strategy.remove": schema({ description: "Remove a repository override and restore global routing, preserving its revision.", params: z.object({ repo: z.string().min(1).max(4096), expect_rev: z.number().int().nonnegative().safe() }) }),
  "activity.list": schema({ description: "Activity log, newest first, with optional repo, kind and task filters.", params: z.object({ before: z.string().min(1).optional(), limit: z.number().int().min(1).max(500).optional(), repo: z.string().min(1).optional(), kinds: z.array(z.enum(ACTIVITY_KINDS)).optional(), taskId: id.optional() }) }),
  "delegation.pause": schema({ description: "Pause new delegation for up to seven days.", params: z.object({for: z.string(), reason: z.string().optional()}) }),
  "delegation.resume": schema({ description: "Resume delegation.", params: z.object({}) }),
  "mode.hold": schema({ description: "Hold a mode until a timestamp or the planner window resets.", params: z.object({mode: z.enum(["strict", "normal", "relaxed", "emergency"]), until: z.number().optional()}) }),
  "mode.release": schema({ description: "Release the held mode and return to pace-derived mode.", params: z.object({}) }),
  "agent.detect": schema({ description: "Detect installed agent CLIs and their versions.", params: z.object({host: id.optional()}) }),
  "job.get": schema({ description: "Read a shared job.", params: z.object({id}) }),
  "job.list": schema({ description: "List retained shared jobs, optionally for a target.", params: z.object({target: id.optional()}) }),
  "job.cancel": schema({ description: "Cancel a job that supports cancellation.", params: z.object({id}) }),
  "task.ask": schema({ description: "Record one question from the current executor, then stop.", params: z.object({id, text:z.string().min(1).max(1000)}) }),
  "client.register": schema({ description: "Register a client with an optional notifier lease; heartbeat every 30 seconds. Desktop clients may opt into capture to receive an ephemeral instance credential.", params: z.object({
      kind: z.enum(CLIENT_KINDS), version: z.string().min(1),
      notifier: z.boolean().optional(), capture: z.boolean().optional(),
      notification_permission: z.enum(NOTIFICATION_PERMISSIONS).optional(),
      notification_alerts: z.enum(NOTIFICATION_ALERTS).optional(),
    }).refine(p => !p.capture || p.kind === "desktop", { path: ["capture"], message: "Only desktop clients can enroll a capture worker" }) }),
  "client.heartbeat": schema({ description: "Renew a client lease, which lapses after 45 seconds without a heartbeat. A boolean `notifier` replaces the client's notifier flag, so a client that can no longer present notifications stops receiving them.", params: z.object({client_id: id, notifier: z.boolean().optional(), notification_permission: z.enum(NOTIFICATION_PERMISSIONS).optional(), notification_alerts: z.enum(NOTIFICATION_ALERTS).optional()}) }),
  "client.list": schema({ description: "Registered clients with live leases.", params: z.object({}) }),
  "account.list": schema({ description: "Accounts, usage and sign-in commands without account emails. Rows carry the account's usage record (usageState, on the snapshot rows too) and diagnostics.readings with the raw provider readings; diagnostics.owner says whether the reading is filed under a login, a folder or an account and whether another account shares it; usageReading is deprecated and removed in protocol 4.0, and reports no windows for reactive and unmetered accounts.", params: z.object({}) }),
  "account.signin": schema({ description: "Open the account login in an available terminal, or return its command.", params: z.union([z.object({name: id, target: z.enum(["auto", "orca", "terminal", "tmux"]).optional(),request_id:z.uuid().optional()}),interactive.omit({interactive:true}).extend({interactive:z.enum(["account-add","account-add-orca","init"])})]) }),
  // `source: opencode` is tried first so it is not read as a pacer-managed endpoint.
  "account.add": schema({ description: "Create a Claude or Codex account home, configure and test a model endpoint, or add an executor for a provider OpenCode is signed in to (source: opencode).", params: z.union([opencodeAccount, z.discriminatedUnion("kind", [
      z.object({kind: z.literal("claude"), name: id, home: z.string().min(1).optional()}),
      z.object({kind: z.literal("codex"), name: id, home: z.string().min(1).optional()}),
      z.object({kind: z.literal("endpoint"), name: id, ...endpointFields}),
    ])]) }),
  "executor.setup.candidates": schema({ description: "OpenCode providers, local model servers and catalog providers that can become executors; no secrets.", params: z.object({}) }),
  "executor.setup.models": schema({ description: "Usable models for one setup candidate, with a recommended pick and usage type.", params: z.object({provider: z.string().min(1), group: setupGroup, base_url: endpointFields.base_url.optional()}) }),
  "executor.setup.connect": schema({ description: "Connect a catalog provider through OpenCode, which stores the key (never pacer). This release runs nothing and returns the opencode auth login command to run in a terminal; an optional key is accepted for later releases and never used or stored.", params: z.object({provider: opencodeProvider, key: z.string().min(1).optional()}) }),
  "executor.models.available": schema({ description: "Models an executor can use, from its provider's live listing (OpenCode, an endpoint connection, Codex's saved model list, cursor-agent or agy); models is null when the listing is unknown.", params: z.object({runner: id, refresh: z.boolean().optional()}) }),
  "account.models": schema({ description: "Discover endpoint models using a supplied or stored key.", params: z.object({name: id.optional(), base_url: endpointFields.base_url.optional(), key: z.string().optional()}) }),
  "account.edit": schema({ description: "Edit a managed endpoint and regenerate its OpenCode provider.", params: endpointEdit }),
  "account.test": schema({ description: "Run an endpoint test task in an isolated temporary git repository.", params: z.object({name: id}) }),
  "account.adopt": schema({ description: "Adopt an external OpenCode provider's URL and model ids, supplying a new key source.", params: z.object({name: id, key_source: endpointFields.key_source, key: endpointFields.key, env_var: endpointFields.env_var}) }),
  "account.remove": schema({ description: "Remove an unused account, optionally deleting its protected-path-checked home.", params: z.object({name: id.regex(/^[a-z0-9][a-z0-9-]*$/, "invalid account name"), delete_home: z.boolean().optional(), delete_key: z.boolean().optional()}) }),
  "account.set": schema({ description: "Set whether an account may use paid overflow after its included quota.", params: z.object({name: id, allow_paid: z.boolean()}) }),
  "runner.add": schema({ description: "Add an agent/account runner to the default routing rule.", params: z.union([interactive.omit({interactive:true}).extend({interactive:z.literal("runner-add")}),z.object({agent: z.enum(AGENTS), account: id.optional(), host: id.optional(), model: z.string().min(1).optional(), rank: z.number().int().nonnegative().optional(), kinds: z.array(z.enum(KINDS)).min(1).optional(), max_tasks: z.number().int().positive().optional(), test: z.boolean().optional()})]) }),
  "runner.check": schema({ description: "Check executor CLI, sign-in, usage and a scratch test task.", params: z.object({id}) }),
  "runner.settings.get": schema({ description: "Read editable executor settings and an opaque revision.", params: z.object({}) }),
  "runner.settings.save": schema({ description: "Atomically save executor order, enabled states and parallel limits against the expected revision.", params: z.object({expectedRevision:z.string().min(1),order:z.array(id),runners:z.array(z.object({id,enabled:z.boolean(),maxTasks:z.number().int().min(1).max(16)}))}) }),
  "runner.models.get": schema({ description: "Read an executor's default and allowed models with tiers, against the strategy revision.", params: z.object({id}) }),
  "runner.models.set": schema({ description: "Atomically save an executor's default and allowed tiered models against the expected revision; every id is checked against the live listing when one is known.", params: z.object({id,expectedRevision:z.string().min(1),default:z.string().min(1),models:modelDeclarationSchema.array().max(256)}) }),
  "runner.models.set_many": schema({ description: "Validate every executor like runner.models.set, then commit all defaults and tiered models in one revision-checked edit; a failed runner writes nothing.", params: z.object({expectedRevision:z.string().min(1),runners:z.array(z.object({id,default:z.string().min(1),models:modelDeclarationSchema.array().max(256)})).min(1).max(64)}) }),
  "runner.set": schema({ description: "Edit an executor's settings and rank.", params: z.object({id,enabled:z.boolean().optional(),model:z.string().min(1).nullable().optional(),max_tasks:z.number().int().positive().optional(),rank:z.number().int().nonnegative().optional()}) }),
  "runner.reorder": schema({ description: "Replace executor priority order.", params: z.object({ids:z.array(id)}) }),
  "runner.remove": schema({ description: "Remove a runner and its routing and pacing order references.", params: z.object({id:id.refine(value=>!!parseRunnerId(value),"invalid runner id")}) }),
  "routing.get": schema({ description: "Routing rules and available executor ids.", params: z.object({}) }),
  "routing.set": schema({ description: "Validate and replace routing rules, keeping the default last and preserving comments.", params: z.object({rules: z.array(z.object({kinds: z.array(z.string()).optional(), executors: z.array(id)}))}) }),
  "host.add": schema({ description: "Add an SSH host alias without connecting to it.", params: z.object({alias: id, ssh: z.string().min(1)}) }),
  "host.suggest": schema({ description: "SSH aliases not already configured as hosts.", params: z.object({ details: z.boolean().optional() }) }),
  "host.get": schema({ description: "Host facts, checks, capacity and recent work.", params: z.object({alias: id}) }),
  "host.set": schema({ description: "Set host capacity, pause new work, or choose recording-only or full live sessions.", params: z.object({alias: id, max_tasks: z.number().int().min(1).max(16).optional(), paused: z.boolean().optional(), session: z.enum(["recording", "full"]).optional()}) }),
  "host.repo.map": schema({ description: "Map a canonical repo key to a host checkout.", params: z.object({alias: id, key: id, path: z.string().trim().min(1)}) }),
  "host.repo.setup": schema({ description: "Clone and set repo identity with explicit consent, as a job.", params: z.object({alias: id, key: id, clone: z.boolean().optional(), identity: z.boolean().optional(), consent: z.literal(true)}) }),
  "host.account.add": schema({ description: "Map a host account folder and return its login command.", params: z.object({alias: id, account: id, home: z.string().trim().min(1)}) }),
  "host.clean": schema({ description: "Preview host branch fates or clean worktrees as a job.", params: z.object({alias: id, dry_run: z.boolean().optional()}) }),
  "host.terminal": schema({ description: "Open an SSH terminal for a host.", params: z.object({alias: id,request_id:z.uuid().optional()}) }),
  "host.remove": schema({ description: "Remove an SSH host unless a runner uses it; local is reserved.", params: z.object({alias: id}) }),
  "config.get": schema({ description: "Allow-listed settings with their sources and compatible planner candidates.", params: z.object({}) }),
  "config.set": schema({ description: "Change a setting with validation, rollback and an undo command; planner requires an integration choice.", params: z.object({ key: z.enum(CONFIG_KEYS), value: z.union([z.string(), z.number(), z.boolean(), z.array(z.string())]), integrations: z.enum(["install", "skip"]).optional() }) }),
  "notifications.get": schema({ description: "Current notification level and sound.", params: z.object({}) }),
  "notifications.set": schema({ description: "Set notification level (off, important, all) and/or sound (pacer, default, off or a built-in macOS sound); only present fields are written.", params: z.object({level: level.optional(), sound: sound.optional()}).refine(p => p.level !== undefined || p.sound !== undefined, "provide level or sound") }),
  "notifications.test": schema({ description: "Send a test notification to the OS presenter.", params: z.object({}) }),
  "notifications.ack": schema({ description: "Acknowledge a notification delivery outcome (desktop clients only).", params: z.object({ client_id: id, key: z.string().min(1).max(512), delivered: z.boolean(), error: z.string().max(512).nullable().optional() }) }),
  "notifications.request": schema({ description: "Request notification permission from the live desktop and wait up to wait_s seconds (default 20, max 25) for the macOS answer.", params: z.object({ wait_s: z.number().int().min(0).max(25).optional() }) }),
  "notifications.health": schema({ description: "Cheap read of the notification check without running the full doctor.", params: z.object({}) }),
  "setup.skip": schema({ description: "Skip an optional setup step.", params: z.object({ step: z.literal("notifications") }) }),
  "machine.get": schema({ description: "This machine's identity: id, name, revision and whether the home looks copied. After a rotation it adds rotatedFrom (the previous id) and rotationSignature (the old key's signed rotation statement, base64).", params: z.object({}) }),
  "machine.set": schema({ description: "Rename this machine against the expected revision. Names are display-only.", params: z.object({ name: z.string().min(1).max(256), expect_rev: z.number().int().positive().safe() }) }),
  "machine.rotate": schema({ description: "Replace this machine's key and id. Paired machines must be told or pair again. An unavailable error with data.rotationPending true (and data.oldId, data.newId) means the new key is already in place but finishing the rotation failed; it completes the next time pacer loads the machine identity.", params: z.object({}) }),
  "doctor.run": schema({ description: "Run setup, service, account and integration diagnostics with fixed isolated Claude handler probes. Configuration and tested handlers do not prove host invocation. No repairs are performed. Each warning or failure carries one remedy { kind: auto|review|user|agent|internal, label, op?, params?, consent?, url?, secondary? } naming a registered operation; params never include consent. consent: true marks an op that requires it: show what will change and send consent: true only after the user's click.", params: z.object({}) }),
  "doctor.fix.delegate": schema({ description: "Start a pacer task to fix (scope fix) or investigate (scope investigate, changes nothing) one failing diagnostics check. The brief is built from the service's latest doctor result for that check, never from client text, and goes through task.delegate routing, pacing and review. The task records diagnosticCheck; accepting it reruns the check and records diagnosticRecheck. Task reads (task.get, task.list, snapshot tasks) expose both.", params: z.object({ check: z.string().min(1).max(256), scope: z.enum(["fix", "investigate"]) }) }),
  "setup.health": schema({ description: "Run the startup Checking setup gate: bounded doctor and setup checks as fixed steps, persist a last-pass fingerprint, and say whether the full-window stage can skip. Removable-volume probes stay out of the gate. trigger update forces the stage after an update.", params: z.object({ trigger: z.enum(["startup", "update", "manual"]).optional() }) }),
  "setup.check": schema({ description: "Read the setup checklist and outstanding steps.", params: z.object({}) }),
  "setup.init": schema({ description: "Create a missing strategy and select a planner without connecting agents.", params: z.object({planner: id}) }),
  "service.install": schema({ description: "Run pacer in the background at login to keep budgets fresh and run delegated tasks, after explicit consent.", params: z.object({consent: z.literal(true)}) }),
  "onboarding.try": schema({ description: "Start a tiny docs delegation in a scratch git repository; returns task_id, executor and repo.", params: z.object({}) }),
  "onboarding.skip": schema({ description: "Skip the first delegation and record the onboarding choice.", params: z.object({}) }),
  "service.status": schema({ description: "Whether the login service is installed and running, with its process id when known.", params: z.object({}) }),
  "work.pause": schema({ description: "Before pacer updates or restarts, pause running work: mark each local running task whose agent is alive as paused and stop that agent, without recording a stop or an attempt. Waits up to wait_s seconds (default 10, maximum 30) for the agents and their runners to exit; a task is listed in paused only then. This service does not resume paused work while it keeps running, until work.resume or for at most 5 minutes; the next service resumes each paused task in the same agent session, worktree and attempt. Idempotent. Owner-only; refused for delegated callers.", params: z.object({wait_s: z.number().min(0).max(30).optional()}) }),
  "work.resume": schema({ description: "End a pause from work.pause in this service and resume the paused work now, for example when an update could not be installed. Returns whether a pause was held. Owner-only; refused for delegated callers.", params: z.object({}) }),
  "service.handover": schema({ description: "After an upgrade, ask older runners to hand their live attempts to this service's version. Waits up to wait_s seconds (default and maximum 60) and returns counts. Owner-only; refused for delegated callers.", params: z.object({wait_s: z.number().int().min(0).max(60).optional()}) }),
  "service.work": schema({ description: "Running tasks and live sessions with their runner and host versions, and the sessions that need Reopen to update. Versions and counts only, never paths.", params: z.object({}) }),
  "plugin.install": schema({ description: "Retired: pacer no longer ships an Orca plugin. Always fails with not_allowed; removed in the next protocol major.", params: z.object({}) }),
  "agent.preview": schema({ description: "Preview agent integration files, the undo command and each file's change (create, update, restore, unchanged or kept) before consenting.", params: z.object({agent}) }),
  "agent.connect": schema({ description: "Connect an agent after explicit consent to write its integration files. Returns installed plus an additive 'undo' flag reporting whether this connect left something undoable (with its revision) or, when it did not, a short reason.", params: z.object({agent, consent: z.boolean().optional(), preview_revision: z.string().optional()}) }),
  "agent.undo": schema({ description: "Undo exactly the files changed by the most recent connect, from its recorded snapshot, after explicit consent bound to that connect's preview revision, within 7 days. Reports restored, removed, reverted and kept files.", params: z.object({agent, consent: z.boolean().optional(), preview_revision: z.string().optional()}) }),
  "agent.disconnect": schema({ description: "Remove an agent integration using its recorded undo actions.", params: z.object({agent}) }),
  "version.get": schema({ description: "Pacer and protocol version metadata.", params: z.object({}) }),
  "host.list": schema({ description: "Configured SSH hosts and running task counts.", params: z.object({}) }),
  "host.check": schema({ description: "Check SSH host prerequisites, checkouts and identity.", params: z.object({ alias: id, repo: z.string().min(1).optional() }) }),
  "task.get": schema({ description: "One task's state and result.", params: z.object({ id }) }),
  "task.retry_options": schema({ description: "Executors available for retry in routing order.", params: z.object({ id }) }),
  "repo.list": schema({ description: "Registered repos with local branches, current first.", params: z.object({}) }),
  "repo.add": schema({ description: "Register a git repository.", params: z.object({path:z.string().min(1).max(4096)}) }),
  "repo.remove": schema({ description: "Remove a repository from the registry.", params: z.object({key:z.string().min(1)}) }),
  "files.search": schema({ description: "Search file paths, read-only, in registered repositories for the command menu: tracked files only, bounded, with matched ranges and the running tasks that changed each file. Writes nothing.", params: filesSearchInputSchema }),
  "task.prune": schema({ description: "Archive old reviewed or dismissed settled tasks; dry_run reports files and bytes without moving them.", params: z.object({ dry_run: z.boolean().optional() }) }),
  "task.restore": schema({ description: "Restore an archived task and its artifacts; conflicting files are never overwritten.", params: z.object({ id }) }),
  "task.clean": schema({ description: "Remove the worktrees of settled, reviewed, dismissed or resolved tasks (branches stay); dry_run reports what would go and the bytes each worktree holds, force ignores uncommitted changes and message retention.", params: z.object({ dry_run: z.boolean().optional(), force: z.boolean().optional() }) }),
  "task.list": schema({ description: "Recent tasks, newest first, always returned as a cursor page. Run step tasks (a workflow step, its retry, or work it delegated) are omitted unless include_run_steps is true. Orchestrate and workflow-root tasks stay omitted.", params: z.object({
    all:z.boolean().optional(), limit:z.number().int().min(1).max(200).optional(), before:id.optional(), repo:z.string().min(1).optional(),
    states:z.array(z.enum(["queued","running","done","partial","failed","limit","stopped","needs_input"])).optional(), executor:id.optional(), since:z.number().nonnegative().optional(),
    q:z.string().min(1).max(200).optional(), include_run_steps:z.boolean().optional(),
  }) }),
  "task.delegate": schema({ description: "Hand a brief to an executor chosen by budget and priority (or `executor`).", params: delegateParams(validBaseShape) }),
  "task.wait": schema({ description: "Block until the task settles or timeout_s passes.", params: z.object({ id, timeout_s: z.number().int().min(1).max(3000).optional() }) }),
  "task.stop": schema({ description: "Stop a task and its executor.", params: z.object({ id, expect_rev }) }),
  "task.answer": schema({ description: "Answer an executor question. A local task with a resumable session continues in that session after project policy admission; otherwise, or when policy holds it, a retry on the same executor. Conflicts unless awaiting input.", params: z.object({ id, text: z.string().min(1).max(2000), expect_rev }) }),
  "task.send": schema({ description: "Deliver one message into an interactive lane's live worker, through any backend that keeps one. Does not create a new attempt. A lane waiting on its question: conflict (answer it instead). Without a live worker whose terminal reports the lane's agent: unavailable; while another client holds the 60-second driving lease: conflict unless force.", params: z.object({ id, text: z.string().min(1).max(4000), force: z.boolean().optional(), expect_rev }) }),
  "task.retry": schema({ description: "Re-delegate a task's stored brief (one active retry per task).", params: z.object({ id, expect_rev, executor: z.string().min(1).max(128).optional(), from_panel: z.boolean().optional() }) }),
  "task.retry_all": schema({ description: "Retry stored briefs, reporting skipped tasks individually.", params: z.object({ ids: z.array(id).min(1).max(100), executor: id.optional(), from_panel: z.boolean().optional() }) }),
  "task.request_review": schema({ description: "Request a human decision on a completed result without accepting it.", params: z.object({ id, note: z.string().trim().min(1).max(2000), expect_rev }) }),
  "task.review": schema({ description: "Record the planner's verdict on a task.", params: z.object({
      id, expect_rev,
      verdict: z.enum(["accept", "reject", "send_back", "retry"]), executor: z.string().optional(), kind: z.string().optional(),
      note: z.string().max(2000).optional(),
      expect_state: z.enum(["queued", "running", "done", "partial", "failed", "limit", "stopped"]).optional(),
    })
      .refine(p => p.verdict !== "send_back" || !!p.note?.trim(), "send_back requires a note")
      .refine(p => p.verdict !== "retry" || !!p.executor?.trim(), "retry requires an executor") }),
  "attention.dismiss": schema({ description: "Dismiss a raised attention item.", params: z.object({id:z.string().min(1).max(256)}) }),
  "attention.snooze": schema({ description: "Snooze a raised attention item.", params: z.object({id:z.string().min(1).max(256),for:z.enum(["1h","4h","1d"])}) }),
  "task.dismiss": schema({ description: "Hide settled tasks; unknown ids are reported.", params: z.object({ ids: z.array(id).min(1).max(100), expect_rev }) }),
  "task.log": schema({ description: "Read up to 256 KiB per output stream from byte offsets. Returns an opaque source identity; reset offsets when it changes.", params: z.object({ id, stdout: z.number().int().nonnegative().optional(), stderr: z.number().int().nonnegative().optional() }) }),
  "task.diff": schema({ description: "Tracked changes against the task's base, plus untracked filenames.", params: z.object({ id, path: z.string().min(1).max(4096).refine(path => !path.includes("\0"), "path must not contain NUL").optional() }) }),
  "runner.list": schema({ description: "Configured executors and their availability.", params: z.object({}) }),
  "runner.block": schema({ description: "Block an executor for a duration, with an optional reason.", params: z.object({ id, for: z.string().optional(), reason: z.string().optional() }) }),
  "runner.unblock": schema({ description: "Remove an executor's manual block.", params: z.object({ id }) }),
  "limits.check": schema({ description: "Provider limits, freshness and usage sources.", params: z.object({}) }),
  "account.usage.check": schema({ description: "Check usage for an account independently of its planner or executor role. Claude requires explicit consent for a quota-consuming small task; poll job.get for progress and observation outcome.", params: z.object({account: id, consent: z.boolean().optional()}) }),
  "limits.refresh": schema({ description: "Refresh configured account usage from each provider's available source without starting an agent turn.", params: z.object({ account: id.optional() }) }),
  "limits.report": schema({ description: "Mark a provider's account exhausted until unix seconds or its cooldown.", params: z.object({ provider: id, until: z.number().optional() }) }),
  "routing.status": schema({ description: "Current budget and routing status.", params: z.object({ repo: z.string().min(1).max(4096).optional() }) }),
  "dispatch.config.get": schema({ description: "Read the active planner and effective dispatcher configuration, including built-in defaults.", params: z.object({}) }),
  "dispatch.tierTargets.get": schema({ description: "Read the active tier targets against the strategy revision; built-in defaults when the setup saves none.", params: z.object({}) }),
  "dispatch.tierTargets.set": schema({ description: "Save tier targets in the active setup against the expected revision; refuses a decreasing mapping.", params: z.object({expectedRevision:z.string().min(1),targets:tierTargetsSchema}) }),
  "dispatch.enforcement": schema({ description: "Read native subagent control certification and exclusion reasons for a repository.", params: z.object({repo:z.string().min(1).max(4096)}) }),
  "dispatch.enforcement.probe": schema({ description: "Start a quota-using native subagent control canary for one local executor and repository.", params: z.object({repo:z.string().min(1).max(4096),runner:id}) }),
  "dispatch.enforcement.consent": schema({ description: "Grant or decline consent for scheduled certification probes on an account. Probes spend the account's own quota to certify its enforcement guard.", params: z.object({account:id,granted:z.boolean()}) }),
  "dispatch.enforcement.denied": schema({ description: "Record a native child denial for the authenticated strict attempt.", params: z.object({agent:z.enum(["claude-code","codex","cursor"])}) }),
  "dispatch.preview": schema({ description: "Preview account/model dispatch using cached observations and the replaceable decision engine. Does not reserve capacity or launch work.", params: previewInputSchema }),
  "dispatch.explain": schema({ description: "Explain, read-only, which executor a request would go to: task.delegate ranking (via: delegate, the default) or dispatch.submit/child ladder (via: dispatch), the reasons, the fallbacks and the planner's cost. Starts, reserves and writes nothing.", params: explainInputSchema }),
  "issue.import": schema({ description: "Read one GitHub issue (title, body, labels, URL, state) of a registered repository through the user's gh login, as capped plain text for a new task. The GitHub repository comes from the checkout's origin remote. Writes nothing.", params: issueImportParams }),
  "issue.search": schema({ description: "Search a registered repository's GitHub issues for a picker (number, title, labels, URL, state) through the user's gh login. Writes nothing.", params: issueSearchParams }),
  "dispatch.submit": schema({ description: "Submit a root work item to the dispatcher.", params: z.object({goal:z.string().min(1).max(20000),repo:z.string().min(1).max(4096),title:z.string().max(500).optional(),kind:id.optional(),acceptance:z.string().max(20000).optional(),acceptance_timeout_min:z.number().int().min(1).max(120).optional(),context:z.string().max(20000).optional(),constraints:z.string().max(20000).optional(),executor:id.optional(),requestId:id.optional(),options:workOptionsSchema.partial().optional()}) }),
  "dispatch.child": schema({ description: "Delegate a scoped child work item using the current attempt's grant and an idempotency key.", params: z.object({goal:z.string().min(1).max(20000),title:z.string().max(500).optional(),kind:id.optional(),acceptance:z.string().max(20000).optional(),acceptance_timeout_min:z.number().int().min(1).max(120).optional(),context:z.string().max(20000).optional(),constraints:z.string().max(20000).optional(),executor:id.optional(),difficulty:delegateShape(validBaseShape).difficulty,model:delegateShape(validBaseShape).model,requestId:id,options:workOptionsSchema.partial().optional()}) }),
  "dispatch.tree": schema({ description: "Scoped nested work tree, selected decisions, dependencies and aggregate execution time.", params: z.object({id}) }),
  "dispatch.list": schema({ description: "Page through work roots or children, optionally filtered by repository and state. Each row carries the executor, its account and the attempt's model (`account`, `model`) beside `executor`. A run step row carries runStep: true. An orchestrate or workflow-root row carries engineOwned: true. exclude_run_steps omits run steps and those engine-owned rows before the page limit, for the ordinary Tasks screen and the Dispatch ledger. An unfiltered list and dispatch by id still return them.", params: z.object({relation:z.enum(["roots","children","all"]).optional(),state:z.enum(["queued","running","done","partial","failed","limit","stopped","needs_input"]).optional(),repo:z.string().min(1).optional(),before:id.optional(),limit:z.number().int().min(1).max(100).optional(),exclude_run_steps:z.boolean().optional()}) }),
  "dispatch.events": schema({ description: "Scoped work timeline after a monotonic cursor.", params: z.object({id,after:z.number().int().nonnegative().optional()}) }),
  "dispatch.wait": schema({ description: "Wait for a work item to settle.", params: z.object({id,timeout_s:z.number().int().min(1).max(3000).optional()}) }),
  "dispatch.review": schema({ description: "Review a child work item after its required children are accepted.", params: z.object({id,accepted:z.boolean(),note:z.string().max(2000).optional(),expect_rev:z.number().int().positive()}) }),
  "dispatch.retry": schema({ description: "Retry a settled managed work item in the same lineage and worktree with a new attempt.", params: z.object({id,expect_rev:z.number().int().positive(),requestId:id,feedback:z.string().max(2000).optional()}) }),
  "dispatch.answer": schema({ description: "Answer a managed executor question and resume the same work item.", params: z.object({id,expect_rev:z.number().int().positive(),requestId:id,text:z.string().min(1).max(2000)}) }),
  "dispatch.stop": schema({ description: "Stop a work subtree at the expected revision.", params: z.object({id,expect_rev}) }),
  "dispatch.dependencies": schema({ description: "Set same-root dependencies with a revision check.", params: z.object({id,dependencies:z.array(id).max(100),expect_rev:z.number().int().positive()}) }),
  "dispatch.dependencies.waive": schema({ description: "Waive a dependency with an audit reason and revision check.", params: z.object({id,dependency:id,reason:z.string().trim().min(1).max(2000),expect_rev:z.number().int().positive()}) }),
  "dispatch.models": schema({ description: "Declared model inventory and observed suggestions with authorization status.", params: z.object({}) }),
  "dispatch.refresh": schema({ description: "Refresh scoped model/capability/usage/health observations with backoff.", params: z.object({runner:id.optional(),force:z.boolean().optional()}) }),
  "dispatch.analytics": schema({ description: "Comparable reviewed outcomes, sample sizes and uncertainty; missing usage stays unknown.", params: z.object({repo:z.string().optional(),kind:id.optional()}) }),
  "insights.summary": schema({ description: "Where the work and tokens went in a period: distinct root tasks and child tasks reached by attempts ended in the period (the union across agent rows, not their sum), token totals with coverage, the spread per agent, a series per bucket, task kinds by agent, ladder rules and skip reasons, plus the previous period for comparison. Acceptance and retry counts retain the first-settle cohort.", params: insightsInputSchema }),
  "dispatch.learning.reset": schema({ description: "Reset derived learning for a repository without deleting work history, and optionally exclude it.", params: z.object({repo:z.string().min(1),excluded:z.boolean().default(false),expect_rev:z.number().nonnegative()}) }),
  "routing.route": schema({ description: "Rank confirmed eligible executors before labelled uncertain fallbacks for an optional task kind.", params: z.object({ kind: z.enum(KINDS).optional(), goal:z.string().min(1).optional(), repo:z.string().min(1).optional(), difficulty: z.enum(["simple","standard","complex"]).optional() }) }),
  "strategy.build": schema({ description: "Open a strategy planning session.", params: z.object({agent:agent.optional(),from:id.optional(),brief:z.string().max(2000).optional(),worktree:z.string().min(1).max(4096).optional(),request_id:z.uuid().optional()}) }),
  "strategy.list": schema({ description: "Available strategies and the active strategy.", params: z.object({}) }),
  "strategy.use": schema({ description: "Activate a named strategy.", params: z.object({ name: z.string().min(1) }) }),
  "strategy.show": schema({ description: "Show a strategy's YAML, summary and active status.", params: z.object({name: id}) }),
  "strategy.preview": schema({ description: "Validate a strategy draft without writing and compare its ranking and routing.", params: z.object({draft}) }),
  "strategy.save": schema({ description: "Save a validated named strategy with a reason, optionally replacing an inactive strategy.", params: z.object({name: id, draft, reason: z.string().min(1), overwrite: z.boolean().optional()}) }),
  "strategy.remove": schema({ description: "Remove a named strategy; default and the active strategy are protected.", params: z.object({name: id}) }),
  "apps.list": schema({ description: "Host apps pacer can add itself to (today: Orca), with detect/status for each card.", params: z.object({}) }),
  "apps.add": schema({ description: "Add pacer to a host app. Without approve, returns approval_required with fingerprint and grants; with approve, finishes only for that exact fingerprint. Concurrent adds are arbitrated by Orca's approval fingerprint; pacer keeps no state of its own for them.", params: z.object({ id: z.string().min(1).max(64), approve: z.string().min(1).max(128).optional() }) }),
  "apps.open": schema({ description: "Show pacer's panel in a host app (Orca: plugin open --panel pacer).", params: z.object({ id: z.string().min(1).max(64) }) }),
  "apps.update": schema({ description: "Update pacer's integration in a host app. May return approval_required like apps.add. Concurrent updates are arbitrated by Orca's approval fingerprint; pacer keeps no state of its own for them.", params: z.object({ id: z.string().min(1).max(64), approve: z.string().min(1).max(128).optional() }) }),
  "apps.remove": schema({ description: "Remove pacer's own integration from a host app. Never touches other plugins. Concurrent removes are arbitrated by Orca; pacer keeps no state of its own for them.", params: z.object({ id: z.string().min(1).max(64) }) }),
  "plugin.list": schema({ description: "Discovered plugins with state, capabilities, grants and pid; starts nothing.", params: z.object({}) }),
  "plugin.enable": schema({ description: "Enable a plugin. An installed plugin without a matching grant returns needs_grant with its capability set (and any UI surfaces or contributed workflow, tool, command and skill names) until called with grant: true. A bundled plugin that is off by default returns not_allowed: it is turned on with its canvas kind (canvas.kind.enable). A plugin whose manifest is refused returns plugin_refused.", params: z.object({ id: pluginId, grant: z.boolean().optional() }) }),
  "plugin.disable": schema({ description: "Stop a plugin and record it as disabled.", params: z.object({ id: pluginId }) }),
  "plugin.remove": schema({ description: "Disable an installed plugin, delete its folder and forget its grant. Bundled plugins return not_allowed.", params: z.object({ id: pluginId }) }),
  "plugin.doctor": schema({ description: "Start enabled plugins if idle and ping each with a 5 s deadline; report protocol versions, served extension points, restarts and errors.", params: z.object({ id: pluginId.optional() }) }),
  "plugin.ui.list": schema({ description: "Every UI surface of every enabled, granted plugin: activity items, panel tabs, settings pages and status items, with visibility. Starts nothing.", params: z.object({}) }),
  "plugin.ui.render": schema({ description: "Render one plugin surface to a validated view document. Starts the plugin if idle, except for status items, which render only while the plugin is ready.", params: z.object({ plugin: pluginId, surface: uiSurface, id: uiId, context: uiContext }) }),
  "plugin.ui.action": schema({ description: "Send a user action on a plugin surface to the plugin. requestId makes a repeat safe.", params: z.object({ plugin: pluginId, surface: uiSurface, id: uiId, action: z.string().regex(/^[A-Za-z0-9._-]{1,64}$/), context: uiContext, requestId: z.string().min(1).max(128), values: z.record(z.string().max(64), z.union([z.string().max(2000), z.number(), z.boolean(), z.null()])).refine(v => Object.keys(v).length <= 20, "at most 20 values").optional() }) }),
  "plugin.ui.visibility": schema({ description: "Show or hide one plugin surface. Service state, so every client agrees. A stale expect_rev returns conflict.", params: z.object({ plugin: pluginId, surface: z.enum(["activity", "panelTab", "settings", "status"]), id: uiId, visible: z.boolean(), expect_rev: z.number().int().nonnegative() }) }),
  "plugin.settings.get": schema({ description: "A plugin's settings schema (from its manifest), saved values and revision.", params: z.object({ plugin: pluginId }) }),
  "plugin.settings.set": schema({ description: "Validate and save a plugin's settings against its manifest schema. A stale expect_rev returns conflict; invalid values return invalid_input with field errors in data.", params: z.object({ plugin: pluginId, values: z.record(z.string(), z.json()), expect_rev: z.number().int().nonnegative() }) }),
  "update.check": schema({ description: "Check the release version, optionally bypassing the cached update check. `plugin` is always null since the Orca plugin was removed.", params: z.object({force: z.boolean().optional()}) }),
  "update.apply": schema({ description: "Apply pacer update as a shared job; package-manager and source installs are refused.", params: z.object({}) }),
} as const satisfies Record<string, OpSchema>;
