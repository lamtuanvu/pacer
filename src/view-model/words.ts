import { agentInfo, agentKey } from "./agents";
/** The one vocabulary for statuses, verdicts, phases and modes. Every surface imports these; none spells a status on its own. */
export type StatusTone = "good" | "warn" | "bad" | "info" | "neutral";
export type Tone = StatusTone;

// Legacy wire/display helpers remain stable for protocol compatibility. App status rendering uses the descriptors below.
const tones: Record<string, StatusTone> = {
  good: "good", info: "info", warn: "warn", bad: "bad", muted: "neutral",
  EXHAUSTED: "bad", AHEAD: "warn", NEAR_LIMIT: "warn", EXPIRING: "warn", EXPIRING_SOON: "warn",
  OK: "good", ON_PACE: "good", BEHIND: "good", UNMETERED: "good",
  behind: "good", on_pace: "good", ahead: "warn", out: "bad",
};
/** Maps a tone or verdict string the service wrote to a status tone; the UI never derives one from numbers. */
export const toneFor = (value: string): StatusTone => Object.hasOwn(tones, value) ? tones[value]! : "neutral";

/** The ONE verdict table (ADR 0030): every label, tone and glyph a verdict can take, upper and legacy lower case.
 * OK and UNMETERED each have exactly one label — "Available" and "Unmetered"; no other table may restate them. */
export interface VerdictLabel { label: string; tone: StatusTone; glyph: string }
export const verdictLabels: Record<string, VerdictLabel> = {
  EXHAUSTED: { label: "Out of quota", tone: "bad", glyph: "!" }, out: { label: "Out of quota", tone: "bad", glyph: "!" },
  NEAR_LIMIT: { label: "Near limit", tone: "warn", glyph: "!" },
  AHEAD: { label: "Ahead of pace", tone: "warn", glyph: "↑" }, ahead: { label: "Ahead of pace", tone: "warn", glyph: "↑" },
  BEHIND: { label: "Behind pace", tone: "good", glyph: "↓" }, behind: { label: "Behind pace", tone: "good", glyph: "↓" },
  EXPIRING: { label: "Expiring soon", tone: "warn", glyph: "!" }, EXPIRING_SOON: { label: "Expiring soon", tone: "warn", glyph: "!" },
  OK: { label: "Available", tone: "good", glyph: "✓" },
  ON_PACE: { label: "On pace", tone: "good", glyph: "✓" }, on_pace: { label: "On pace", tone: "good", glyph: "✓" },
  UNMETERED: { label: "Unmetered", tone: "good", glyph: "∞" },
  UNKNOWN: { label: "Usage unknown", tone: "neutral", glyph: "?" }, unknown: { label: "Usage unknown", tone: "neutral", glyph: "?" },
};
export const verdictWords = (v: string): string => Object.hasOwn(verdictLabels, v) ? verdictLabels[v]!.label : "Unknown";

const phases: Record<string, string> = { driving: "You're driving", starting: "Starting", working: "Editing", testing: "Testing", idle: "Idle", "lost-contact": "Lost contact", queued: "Queued" };
export const phaseWords = (phase: string): string => Object.hasOwn(phases, phase) ? phases[phase]! : phase;
export const modeWords = (mode: string): string => mode ? mode[0]!.toUpperCase() + mode.slice(1).toLowerCase() : mode;

/** The fields of an account that labels need; the app's richer Account type satisfies it. */
export interface AccountLike { name: string; runners?: string[]; source?: string; folder?: string; kind?: string; connection?: { base_url_host?: string } }

/** Public labels shared by every screen; account names distinguish endpoints. */
export function executorLabel(id: string | null | undefined, accounts: AccountLike[] = []): string {
  if (!id) return "Automatic";
  const [local, host] = id.split("@");
  const [agent, name] = local!.split("#");
  const account = accounts.find(a => a.runners?.includes(id) || a.name === name);
  const native = agentKey(agent!) ? agentInfo(agent!).name : undefined;
  const defaultAccount = account?.source === "default" || (account?.folder && (
    (agent === "codex" && account.folder.endsWith("/.codex")) ||
    (agent === "claude-code" && account.folder.endsWith("/.claude"))
  ));
  const suffix = name && !defaultAccount ? ` · ${account?.name ?? name}` : "";
  // Known agents and accounts (BytePlus, Local model) get their proper names; a user-named account keeps its name.
  const known = (id: string | undefined) => id && agentKey(id) ? agentInfo(id).name : id;
  const label = agent === "opencode" ? `${known(account?.name ?? name) ?? "OpenCode"}` : `${native ?? known(agent)}${suffix}`;
  return label + (host ? ` on ${host}` : "");
}
/** A known default account uses its agent name; a named account retains its suffix. */
export function accountLabel(account: AccountLike & { agent?: string }): string {
  const runner = account.runners?.[0];
  if (runner) return executorLabel(runner, [account]);
  const agent = account.agent ?? (account.kind === "claude" ? "claude-code" : account.kind === "endpoint" ? "opencode" : account.kind) ?? account.name;
  if (agent === "opencode") return agentInfo(account.name).name;
  const name = agentInfo(agent).name;
  return account.source === "default" || agentKey(account.name) === agentKey(agent) && agentKey(agent) !== null ? name : `${name} · ${account.name}`;
}
export function executorCaption(account?: AccountLike): string {
  if (account?.kind !== "endpoint") return "Agent CLI";
  return account.connection?.base_url_host ? `Model endpoint · ${account.connection.base_url_host}` : "External OpenCode provider";
}
export interface Status { label: string; tone: Tone; glyph: string }
const status = (label: string, tone: Tone, glyph: string): Status => ({ label, tone, glyph });
/** A workflow run that cannot go on by itself. */
export const runBlocked: Status = status("Run blocked", "bad", "✕");
const unknownStatus = status("Unknown", "neutral", "?");
const taskStates: Record<string, Status> = {
  needs_input: status("Needs your answer", "warn", "!"), running: status("Working", "info", "▶"),
  queued: status("Queued", "neutral", "…"), done: status("Completed", "good", "✓"),
  partial: status("Incomplete", "warn", "!"), failed: status("Failed", "bad", "✕"),
  limit: status("Out of quota", "bad", "!"), stopped: status("Stopped", "neutral", "■"),
};
const sessionStates: Record<string, Status> = {
  driving: status("You're driving", "info", "▶"), starting: status("Starting", "info", "▶"),
  working: status("Editing", "info", "▶"), testing: status("Testing", "info", "▶"),
  idle: status("Idle", "warn", "…"), "lost-contact": status("Lost contact", "bad", "!"),
  queued: taskStates.queued!,
};
const waitingReview = status("Review requested", "warn", "◐");
/** A workflow merge that conflicted, on its attention item and its record task. */
export const mergeConflictStatus: Status = status("Merge conflict", "warn", "!");
/** A workflow code step that waits for its verdict, wherever it is shown. */
export const stepReviewStatus: Status = status("Waiting for review", "info", "◐");
export interface TaskStatusInput { activeAgentSessions?:number; interactionMode?: import("../tasks/types").InteractionMode; conversation?: import("../tasks/types").ConversationState; dismissed?: boolean; resolved?: string | null; retriedBy?: string | null; state: string; review?: { accepted: boolean } | null; acceptanceState?: string; phase?: string; progress?: { phase?: string } | null }
export function taskStatus(task: TaskStatusInput): Status {
  if(task.activeAgentSessions)return status("Working", "info", "▶");
  if (task.interactionMode === "conversation" && task.state === "running") {
    if (task.conversation?.activity === "idle") return status("Ready for input", "neutral", "…");
    if (task.conversation?.activity === "waiting") return status("Needs input", "warn", "?");
    if (task.conversation?.activity === "working") return status("Working", "info", "▶");
  }
  const phase = task.progress?.phase ?? task.phase;
  if (task.state === "running" && phase && Object.hasOwn(sessionStates, phase)) return sessionStatus(phase);
  return Object.hasOwn(taskStates, task.state) ? taskStates[task.state]! : unknownStatus;
}
/** Task destinations combine execution, checks and explicit review handoffs. */
export function taskPageStatus(task: TaskStatusInput & {reviewRequest?: unknown; acceptance?: {state:string}}): Status {
  if (task.acceptance?.state === "failed" || task.acceptanceState === "failed") return status("Checks failed", "bad", "✕");
  if (task.review) return taskOutcome(task);
  if (task.reviewRequest && !task.dismissed && !task.resolved && !task.retriedBy) return status("Waiting for review", "info", "◐");
  return taskStatus(task);
}
export function taskOutcome(task: TaskStatusInput): Status {
  return task.review ? task.review.accepted ? status("Accepted", "good", "✓") : status("Rejected", "bad", "✕")
    : status("Outcome not recorded", "neutral", "—");
}
export const sessionStatus = (phase: string): Status => Object.hasOwn(sessionStates, phase) ? sessionStates[phase]! : unknownStatus;
const executorStates: Record<string, Status> = {
  ready: status("Ready", "good", "✓"), busy: status("Busy", "info", "▶"), full: status("At capacity", "info", "■"),
  failing: status("Failing", "warn", "!"), down: status("Unavailable", "bad", "✕"),
  blocked: status("Blocked", "neutral", "■"), exhausted: taskStates.limit!,
  disabled: status("Disabled", "neutral", "■"), checking: status("Checking", "info", "…"),
};
export const executorStatus = (state: string): Status => Object.hasOwn(executorStates, state) ? executorStates[state]! : unknownStatus;
const endpointStates: Record<string, Status> = {
  ready: executorStates.ready!, not_tested: status("Not tested", "neutral", "…"),
  not_working: status("Not working", "bad", "✕"), key_missing: status("Key missing", "bad", "✕"),
  external: status("External provider", "neutral", "■"),
};
/** An executor row's label: a ready but not-tested endpoint reads "Not tested", like its account. */
export function executorRowStatus(row: { state: string; untested?: boolean; recentFailures?: number; lastCheck?: { passed: boolean } | null }): Status {
  if (row.state === "failing" && row.lastCheck?.passed !== false && (row.recentFailures ?? 0) >= 2) {
    return status("Recent task failures", "warn", "!");
  }
  return row.state === "ready" && row.untested ? endpointStates.not_tested! : executorStatus(row.state);
}
export interface AccountStateInput { kind?: string; signedIn?: boolean | null; state?: string | { state?: string } }
/**
 * One readiness label per account. Native accounts show local sign-in; endpoint
 * accounts have keys rather than a sign-in, so they show their endpoint state.
 */
export function accountStatus(account: AccountStateInput): Status {
  const state = typeof account.state === "string" ? account.state : account.state?.state;
  if (account.kind === "endpoint") return state && Object.hasOwn(endpointStates, state) ? endpointStates[state]! : unknownStatus;
  if (state === "no_subscription") return status("No subscription", "neutral", "■");
  if (account.signedIn === true) return status("Signed in", "good", "✓");
  if (account.signedIn === false) return status("Signed out", "bad", "✕");
  return unknownStatus;
}
/** Sign-in help applies only to a native account known to be signed out. */
export const accountNeedsSignIn = (account: AccountStateInput): boolean => account.kind !== "endpoint" && account.signedIn === false;
const paceAliases: Record<string, string> = {
  BEHIND: "behind", ON_PACE: "on_pace", AHEAD: "ahead", EXHAUSTED: "out",
};
/** One verdict table backs every pace label; aliases only retire older payload spellings. */
export function paceStatus(verdict: string): Status {
  const canonical = Object.hasOwn(paceAliases, verdict) ? paceAliases[verdict]! : verdict;
  const entry = Object.hasOwn(verdictLabels, canonical) ? verdictLabels[canonical]! : verdictLabels.unknown!;
  return status(entry.label, entry.tone, entry.glyph);
}
export function attentionStatus(item: { kind: string; taskId?: string; gate?: { kind: string } }, tasks: (TaskStatusInput & { id: string })[] = []): Status {
  const task = tasks.find(t => t.id === item.taskId);
  if (item.gate?.kind === "step_conflict" || item.gate?.kind === "branch_conflict") return mergeConflictStatus;
  if (item.gate?.kind === "step_review") return stepReviewStatus;
  if (item.gate?.kind === "adoption" || item.kind === "orchestrator_failed") return runBlocked;
  if (item.kind === "publish_hold") return status("Publishing failed", "bad", "✕");
  if (item.kind === "review") return waitingReview;
  if (item.kind === "message") return status("Waiting on you", "warn", "!");
  if (item.kind === "failed" && (task?.state === "done" || task?.acceptanceState === "failed")) return status("Checks failed", "bad", "✕");
  if (task) return taskStatus(task);
  return ({ review: waitingReview, question: taskStates.needs_input!, failed: taskStates.failed!, limit: taskStates.limit!,
    executor_down: executorStates.down!, host_down: executorStates.down!, stuck: sessionStates.idle! } as Record<string, Status>)[item.kind] ?? status("Needs attention", "warn", "!");
}

/** Compact status-line vocabulary, shared with integrations. */
export const offlineWords = "pacer not running · pacer serve";
/** The name shown for the machine pacer runs on, wherever a host is named. */
export const localHostWords = "This Mac";
/** Task boards distinguish local execution from a named remote host. */
export const localTaskHostWords = "Local Mac";
/** Attention raised by a subtask, shown on its collapsed parent so the tint is never the only signal. */
/** Plain copy for a managed task whose grant lets it start and message its own sub-agents. */
export const COORDINATES = "This task can coordinate sub-agents.";
/** Why a task a person started runs without coordinating sub-agents (`TaskRecord.managedSkip.reason`). */
const managedSkipReasons: Record<string, string> = {
  interactive: "its executor runs in an interactive session, where pacer cannot block sub-agents.",
  unsupported: "its executors cannot have their own sub-agents blocked yet.",
  unverified: "pacer has not confirmed it can block sub-agents for its executors yet.",
  unavailable: "no executor that pacer can check for sub-agent control is available.",
  refused: "pacer could not confirm sub-agent control when the task started, so it runs on its own.",
};
export const managedSkipWords = (reason: string): string =>
  `Can't coordinate sub-agents here: ${Object.hasOwn(managedSkipReasons, reason) ? managedSkipReasons[reason] : managedSkipReasons.unavailable}`;
export const subtaskAttentionWords = (label: string): string => `Subtask: ${label}`;
export const compactVerdictWords = (verdict: string): string =>
  verdict === "out" || verdict === "EXHAUSTED" ? "out" : verdict === "ahead" || verdict === "AHEAD" ? "ahead" : "";

/** Human-facing percentages never expose floating-point precision. */
export const percentage = (value: number): string => `${Math.round(value)}%`;

/** Policy metadata is independent of planner pacing mode; missing old-service data stays unknown. */
export interface PolicySummary { mode: "open" | "closed"; plugins: number }
/** The count is of policy plugins only (ones that admit or refuse actions), never of every enabled plugin. */
const policyPlugins = (n: number): string => `${n} policy ${n === 1 ? "plugin" : "plugins"}`;
export function policyWords(policy?: PolicySummary): string {
  if (!policy) return "policy: unknown";
  return policy.mode === "closed" ? `policy: closed (${policy.plugins} ${policy.plugins === 1 ? "plugin" : "plugins"})` : "policy: open";
}
/** What the mode does, without repeating the plugin count the closed words already carry (UI-15). */
export function policyDetail(policy?: PolicySummary): string {
  if (!policy) return "not reported by this service";
  if (policy.mode === "closed") return "a failing plugin blocks the action";
  return policy.plugins === 0 ? "no policy plugins" : `${policyPlugins(policy.plugins)} · a failing one is ignored`;
}
/** Visible app caption: the mode and its detail as text, not a hover-only title. */
export const policyCaption = (policy?: PolicySummary): string => `${policyWords(policy)} · ${policyDetail(policy)}`;

/** Width-constrained terminals: slash separates the mode from the enabled plugin count. */
export function compactPolicyWords(policy?: PolicySummary): string {
  return policy ? `policy:${policy.mode}/${policy.plugins}` : "policy:unknown";
}
/** Why the service refused a message, from its `data.reason`; never the raw code (UI-12, UI-13). */
const messageRefusals: Record<string, string> = {
  msg_forbidden: "A messaging rule does not allow you to message this task.",
  msg_node_closed: "This task is closed for messages.",
  msg_worktree_unavailable: "This task's worktree was cleaned up, so it can't continue. Retry it or start a new task.",
  msg_cap_reached: "Too many messages at once. Wait a minute and send again.",
  msg_too_large: "This message is too long to send.",
  msg_live_unavailable: "This task can't take answers here yet. Answer it in its session.",
  msg_request_mismatch: "This answer was already sent with different text. Refresh and try again.",
};
export const messageRefusalWords = (reason: unknown): string =>
  typeof reason === "string" && Object.hasOwn(messageRefusals, reason) ? messageRefusals[reason]! : "The message was not sent. Try again.";
/** What became of a sent answer, from msg.send's `delivery`. */
const answerDeliveries: Record<string, string> = {
  turn_started: "Answer sent. The task is continuing.",
  queued: "Answer sent. The task will continue next.",
  pull: "Answer sent. The task will read it.",
  held: "Answer held, not delivered yet: a messaging rule needs your confirmation first. The question stays open.",
  closed: "Answer saved, but this task no longer takes messages.",
  cap: "Answer saved, but the task can't continue now. It has reached its limit.",
  live_unavailable: "Answer saved, but the task can't continue from here yet.",
  no_session: "Answer saved, but the task has no session to continue.",
};
/** Why a message to a run's planner task is held: no turn and no live session carries it. */
export const PLANNER_HOLD = "this task is a workflow planner, which takes no messages; only the person's answers to its own questions reach it";
export const answerDeliveryWords = (delivery: unknown, hold?: { reason?: unknown }): string =>
  // A planner hold is not project policy and is not waiting for msg confirm.
  delivery === "held" && hold?.reason === PLANNER_HOLD ? `Answer held, not delivered yet: ${PLANNER_HOLD}. The question stays open.`
    // Project policy held the task's next turn: say why; the answer waits with the question still open.
    : delivery === "held" && typeof hold?.reason === "string" ? `Answer held, not delivered yet: project policy holds this task (${hold.reason}). The question stays open.`
    : typeof delivery === "string" && Object.hasOwn(answerDeliveries, delivery) ? answerDeliveries[delivery]! : "Answer sent.";
/** Stable task-local identity for independently controlled conversations. */
export const agentSessionLabel=(executor:string,ordinal:number)=>`${executorLabel(executor)} · Session ${ordinal}`;

/** Message thread copy shared by the app and TUI. */
const messageKinds: Record<string, string> = { question: "Question", answer: "Answer", report: "Report", nudge: "Reminder", close: "Closed" };
export const messageKindWords = (kind: string): string | null => Object.hasOwn(messageKinds, kind) ? messageKinds[kind]! : null;
const messageDeliveries: Record<string, string> = { turn_started: "Sent. The task is picking it up.", queued: "Sent. The task reads it when its current step ends.", live: "Sent to the live session.", pull: "Sent. The task reads it with its next step.", held: "Sent. A messaging rule holds it until you confirm.", cap: "Sent, but this task tree has reached its turn limit.", no_session: "Sent, but this task can't resume its session to read it.", live_unavailable: "Sent, but this live session can't receive it yet.", closed: "Sent, but this task is closed for messages." };
export const messageDeliveryWords = (delivery: string | undefined, hold?: { reason?: unknown }): string =>
  // A planner hold is never delivered: do not read as "Sent." (R3).
  delivery === "held" && hold?.reason === PLANNER_HOLD ? `Not delivered: ${PLANNER_HOLD}`
    : delivery && Object.hasOwn(messageDeliveries, delivery) ? messageDeliveries[delivery]! : "Sent.";
/** The one rule for where a message can never be delivered: a workflow planner task takes none; only the
 *  person's answers to its own questions reach it. No surface offers a message control for such a task. */
export const takesMessages = (task?: { kind?: string | null } | null): boolean => task?.kind !== "orchestrate";
/** A message to such a task that has not arrived never will. */
export const neverDelivered = (message: { status?: string }): boolean =>
  message.status === undefined || message.status === "pending" || message.status === "held";
export const notDeliveredWords = "Not delivered";
export const noMessagesWords = "This workflow planner takes no messages. Only your answers to its own questions reach it.";
export const stalledWords = "Stalled — needs a decision";
export const handBackWords = "Waiting for you to hand back the terminal";
