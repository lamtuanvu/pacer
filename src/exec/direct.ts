import { redactEndpointError } from "../endpoints/state";
import { withLock } from '../core/lock';
import { materializeAgentReporting } from "../session/agent-reporting";
import { ensureProviderIntegration } from "../core/integrations";
import { advertiseHandover, commitHandoverIfRequested, withAttemptWork, withdrawHandover } from "../tasks/handover";
import { probeAgentSession } from "../session/agent-probe";
import { conversationIdentity } from "../session/native-identity";
import { conversationActivity } from "../session/conversation";
import { workspaceBusy } from "../session/agents-state";
import { prepareAgentSession, agentSessionCapabilities } from "../plugins/agent-session";
import { resolveAttachments } from "../attachments/claims";
import { attachmentDirectory } from "../attachments/store";
import { executorExclusion } from "../executors/availability";
import { prepareInteractive, requireCodexInteractive, cleanSummary, readReport, transcriptReport, sessionTranscript, lastErrorLine, LAST_ERROR_PREFIX } from "../session/reports";
import { humanDriving } from "../supervisor/active-time";
import { mkdirSync, existsSync, readFileSync, writeFileSync, appendFileSync, openSync, readSync, closeSync, renameSync, unlinkSync, rmSync, statSync } from "node:fs";
import { join } from "node:path";
import { randomUUID } from "node:crypto";
import { loadStrategy, strategyPath, type ProviderCfg } from "../config/strategy";
import { IDLE_AFTER_S, IDLE_FAIL_S, TRANSIENT_RETRY_S, type ExecutionCfg, validateExecution } from "../config/execution";
import { publish } from "../link/publish";
import { pidAlive } from "../link/store";
import { gitInfo, realpathSafe } from "../core/git";
import { tasksDir, listTasksWhere, readTask, updateTask } from "../tasks/store";
import { progressBase, resolvePlacement, reuseWorktreePlacement, type Attempt, type RunRef, type TaskRecord } from "../tasks/types";
import type { Ctx } from "../types";
import { parseRunnerId } from "../config/runner-id";
import { resolveRunner } from "../config/runner-id";
import { reduceClaudeStream, USAGE_FILE } from "../tokens/extract";
import { claudeResultFromStream, captureClaudeStreamUsageFile } from "../usage/claude";
import { readAccountUsage } from "../usage";
import { RemoteRunIO } from "../remote/run-io";
import { runRemoteAttempt } from "../remote/attempt";
import { hasCommittedWork } from "../remote/committed-work";
import { pluginRegistry } from "../plugins";
import { issueConfiguredHostReadFrom } from "../plugins/host-read-from-issuer";
import { issueConfiguredHostAttemptPreflight } from "../plugins/host-attempt-preflight-issuer";
import { headlessTurnPath, launchFor, launchModeFor, providerEnv, taskLaunchChoice, resumeHeadlessFor, resumeLaunchFor, type Launch, type LaunchModeChoice } from "./launch";
import { deliberatelyPaused, pausedForUpdate, pauseHeld, RESUME_NOTE, runChild } from "../tasks/pause";
import { processIdentity } from "../tasks/process-identity";
import { planOrchestratorLaunch } from "./orchestrator-launch";
import { nativeResumeRejected, sessionResumeRejected } from "../workflow/planner-session";
import { claimTurnMessages, renderReplayThread, renderTurnPrompt } from "../messaging/turns";
import { liveTick } from "../messaging/live";
import { heldOpenForHuman } from "../messaging/participants";
import { parseOpencodeSessions } from "../session/takeover";
import { claudeConfigFile, grantClaudeFolderTrust, projectMcpChoices, type McpChoices } from "./claude-trust";
import { providerRetryingReason } from "./broken";
import { compatibleBuildSession, incompatibleTakeover, isCursorFamily, resolveBuildCli } from "./cursor-cli";
import { LIMIT_QUIET_S, type RetryBanner, detectLimit, detectSessionLimit, renderedScreen, retryBanner, retryBannerHint, sessionLimitExcerpt, sessionLimitText, tailText } from "./limits";
import { type ExecResult, executorEnv, execProcess } from "./process";
import { cachedLoginPath, profileColor, profileKeys, strictServiceEnv, terminalEnv, terminalEnvNote, terminalEnvRecord, terminalUmask, type TerminalEnv } from "./login-env";
import { recordDefaultFolder, recordRunFolder, withDefaultFolder } from "./account-folder";
import { buildPrompt } from "./prompt";
import { localRunIO, readOutput, readRun, startRun } from "../supervisor/run";
import { type SuperviseEnd, supervise } from "../supervisor/supervise";
import { receiveQuestion, transferBack, transferred } from "../remote/transfer";
import { taskWorktreePath, taskWorktreesDir, createTaskWorktree, resolveWorktreeBase } from "../supervisor/worktree";
import { gitFingerprint, idleSeconds, nextProgress } from "../supervisor/progress";
import { claudeStreamReport } from "./stream-report";
import { STRICT_INTERACTIVE_REASON, strictClaudeLaunch } from "../dispatch/enforcement";

export const REPORT_CHARS = 4000;

export interface AttemptOutcome { takeover?: boolean; attempt: Attempt; exec: ExecResult; report: string; backend?: string; worktree?: string; partial?: string; resumeRejected?: boolean;
  /** A paused attempt's agent session could not be resumed (src/tasks/pause.ts); the reason, for the task's report. */
  sessionLost?: string }

export function tail(s: string, n: number): string {
  return s.length > n ? s.slice(-n) : s;
}

export function outcome(cfg: ProviderCfg, startedAt: number, exec: ExecResult, log: string, report: string, skipLimits = false): AttemptOutcome {
  return {
    backend: "direct",
    exec,
    report,
    attempt: {
      executor: cfg.id, model: cfg.model, startedAt, endedAt: Date.now() / 1000,
      exitCode: exec.code, timedOut: exec.timedOut, limitHit: !skipLimits && detectLimit(cfg.id, cfg.session === "interactive" ? {...exec, stdout: report, stderr: ""} : exec), log,
    },
  };
}

export const runDir = (ctx: Ctx, taskId: string, attempt: number) => join(ctx.pacerHome, "runs", taskId, String(attempt));

export function loadExec(ctx: Ctx): ExecutionCfg {
  try { return validateExecution(loadStrategy(ctx).execution); } catch { return validateExecution(undefined); }
}

export function parseSessionHeader(header: string): string | undefined {
  return /(?:^|\n)\s*session id:\s*([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})(?=\s|$)/i.exec(header)?.[1];
}
/** Identity hook, Codex header, then an OpenCode id this attempt added. One path for headless, interactive, and owned runs. */
export async function discoverAttemptSession(ctx: Ctx, task: TaskRecord, run: RunRef) {
  if (run.host || run.agentSession) return;
  try {
    const id = readFileSync(join(run.dir, "agent-session-id"), "utf8").trim();
    if (/^[A-Za-z0-9_-]{1,128}$/.test(id)) {
      run.agentSession = {id, source: "lookup"};
      updateTask(ctx, task.id, t => {if (t.run?.dir === run.dir) {t.run.agentSession = run.agentSession; if (t.conversation) t.conversation.agentSessionId = id;}});
      return;
    }
  } catch { /* no identity hook yet */ }
  if ((parseRunnerId(run.executor)?.agent ?? run.executor) === "codex") {
    try {
      const fd = openSync(join(run.dir, existsSync(join(run.dir, "session.json")) && !(existsSync(join(run.dir,"session.host")) && readFileSync(join(run.dir,"session.host"),"utf8").trim() === "none") ? "stdout" : "stderr"), "r");
      let header: string;
      try { const bytes = Buffer.alloc(16 * 1024); header = bytes.subarray(0, readSync(fd, bytes, 0, bytes.length, 0)).toString("utf8"); } finally { closeSync(fd); }
      const id = parseSessionHeader(header);
      if (id) {
        run.agentSession = {id, source:"header"};
        updateTask(ctx, task.id, t => { if (t.run?.dir === run.dir) t.run.agentSession = run.agentSession; });
        return;
      }
    } catch { /* header may not have been written yet */ }
  }
}

export async function discoverAttemptSessionForDir(ctx: Ctx, taskId: string, dir: string): Promise<void> {
  const task = readTask(ctx, taskId);
  const run = task?.run;
  if (!task || !run || run.dir !== dir) return;
  await discoverAttemptSession(ctx, task, run);
}

/** Seconds between replays of a run's recording while its output hints at a provider retry banner. */
const RETRY_RENDER_S = 10;
/** Raw recording bytes checked for a retry banner hint; a TUI redraws its banner's text within this window. */
const RETRY_HINT_BYTES = 64 * 1024;
const ESCAPES = /\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-_])/g;

/** Size and modification time of a run's recording files, to recheck it only after it has grown. */
function recordingStamp(dir: string): string {
  return ["session.log", "session.ckpt"].map(name => { try { const st = statSync(join(dir, name)); return `${st.size}:${st.mtimeMs}`; } catch { return "-"; } }).join("/");
}

/** The worktree's git fingerprint from its status, HEAD and diff, or undefined when git cannot read it. */
export async function workFingerprint(ctx: Ctx, workdir: string, status?: {code: number; stdout: string}): Promise<string | undefined> {
  const st = status ?? await ctx.run(["git", "-C", workdir, "status", "--porcelain=v1", "-z"], 15_000);
  const head = await ctx.run(["git", "-C", workdir, "rev-parse", "--verify", "-q", "HEAD"], 15_000);
  const diff = await ctx.run(["git", "-C", workdir, "diff", "HEAD"], 15_000);
  return st.code === 0 && diff.code === 0 ? gitFingerprint(st.stdout, diff.stdout, head.code === 0 ? head.stdout.trim() : "") : undefined;
}

/** Persist a run's retry window on the task's run; null clears it. */
export function rememberRetry(ctx: Ctx, taskId: string, run: RunRef, value: RunRef["retryBanner"] | null): void {
  if (value === null) delete run.retryBanner; else run.retryBanner = value;
  try {
    updateTask(ctx, taskId, t => { if (t.run?.dir === run.dir) { if (value === null) delete t.run.retryBanner; else t.run.retryBanner = value; } });
  } catch { /* retry bookkeeping is best effort */ }
}

/** The rendered retry banner, reused until the recording grows and replayed at most every RETRY_RENDER_S. */
export interface RetryWatch { banner: RetryBanner | null; hinted: boolean; hintStamp: string; renderedAt: number; renderedStamp: string }
export const retryWatch = (): RetryWatch => ({banner: null, hinted: false, hintStamp: "", renderedAt: -Infinity, renderedStamp: ""});

/**
 * An agent stuck retrying its provider keeps animating its banner, so neither the quiet check nor idleness ends it:
 * "limit" for a rate-limit banner, "provider" once a transient one outlasts `windowS` without progress. Progress clears
 * the window, whether or not the run is `watching`; a banner that clears and returns without progress keeps it. The
 * caller passes `progressed`, or `fingerprint` to compare the worktree with the one persisted when the window opened.
 */
export async function retryLoopVerdict(ctx: Ctx, taskId: string, run: RunRef, now: number, o: {watch: RetryWatch; watching: boolean; windowS: number;
  progressed?: boolean; fingerprint?: () => Promise<string | undefined>}): Promise<"limit" | "provider" | null> {
  const w = o.watch;
  if (o.watching) {
    // The plain transcript drops cursor-positioned text, so the hint reads the raw recording without its escapes.
    const stamp = recordingStamp(run.dir);
    if (stamp !== w.hintStamp) { w.hintStamp = stamp; w.hinted = retryBannerHint(run.executor, tailText(join(run.dir, "session.log"), RETRY_HINT_BYTES).replace(ESCAPES, "")); }
    if (!w.hinted) w.banner = null;
    else if (stamp !== w.renderedStamp && now - w.renderedAt >= RETRY_RENDER_S) {
      w.renderedAt = now; w.renderedStamp = stamp;
      w.banner = retryBanner(run.executor, await renderedScreen(run.dir));
    }
    if (w.banner?.kind === "limit") return "limit";
  }
  let progressed = o.progressed ?? false, fingerprint: string | undefined;
  if (o.fingerprint && run.retryBanner?.fingerprint !== undefined) {
    fingerprint = await o.fingerprint();
    progressed ||= fingerprint !== undefined && fingerprint !== run.retryBanner.fingerprint;
  }
  if (progressed && run.retryBanner) rememberRetry(ctx, taskId, run, null);
  if (!o.watching || w.banner?.kind !== "transient") return null;
  if (run.retryBanner) return now - run.retryBanner.since >= o.windowS ? "provider" : null;
  if (o.fingerprint) fingerprint ??= await o.fingerprint();
  rememberRetry(ctx, taskId, run, {since: now, reason: w.banner.reason, ...(fingerprint === undefined ? {} : {fingerprint})});
  return null;
}

/**
 * Progress every poll (written at most every 10 s or on a phase change); git activity every 30 s; idle stop after idleFailS.
 * A caller that acts on a "limit" verdict passes `watch` to read the banner that decided it.
 */
export function progressPoller(ctx: Ctx, task: TaskRecord, run: RunRef, watch: RetryWatch = retryWatch()) {
  const ex = loadExec(ctx), scale = Number(ctx.env.PACER_IDLE_SCALE ?? "1") || 1; // PACER_IDLE_SCALE: test-only
  const idleAfter = (ex.idleAfterS ?? IDLE_AFTER_S) * scale, idleFail = (ex.idleFailS ?? IDLE_FAIL_S) * scale;
  const transientRetry = ex.transientRetryS ?? TRANSIENT_RETRY_S;
  let files = 0, commits = 0, gitAt = 0, writtenAt = 0, alerted = run.idleAlertedAt !== undefined;
  let fingerprint: string | undefined;
  let waiting = !!run.waitKey, controlled = false;
  let waitKey: string | undefined = run.waitKey;
  let resumedAt = 0;
  let prev = readTask(ctx, task.id)?.progress;
  let limitCheckedBytes = -1;
  const remember = (patch: {waitKey?: string | null; idleAlertedAt?: number}) => {
    if (patch.waitKey === null) delete run.waitKey; else if (patch.waitKey !== undefined) run.waitKey = patch.waitKey;
    if (patch.idleAlertedAt !== undefined) run.idleAlertedAt = patch.idleAlertedAt;
    try {
      updateTask(ctx, task.id, t => {
        if (t.run?.dir !== run.dir) return;
        if (patch.waitKey === null) delete t.run.waitKey; else if (patch.waitKey !== undefined) t.run.waitKey = patch.waitKey;
        if (patch.idleAlertedAt !== undefined) t.run.idleAlertedAt = patch.idleAlertedAt;
      });
    } catch { /* alert bookkeeping is best effort */ }
  };
  return async (s: import("../supervisor/run").RunState): Promise<"continue" | "idle" | "asked" | "limit" | "provider"> => {
    const now = Date.now() / 1000;
    await discoverAttemptSession(ctx, task, run);
    const driving = humanDriving(s, now * 1000);
    const watching = !!s.interactive && !driving && !run.host && !run.takeover && run.interactionMode !== "conversation";
    // An interactive agent that hits its plan limit prints the error and waits; nothing ends the run on its own.
    if (watching && s.stdoutBytes !== limitCheckedBytes && now - (s.lastOutputAt ?? now) >= LIMIT_QUIET_S) {
      limitCheckedBytes = s.stdoutBytes;
      if (detectSessionLimit(run.executor, sessionLimitText(run.dir))) return "limit";
    }
    if ((waiting && s.report?.status !== "needs-input" && s.report?.status !== "turn-ended") || (controlled && !driving)) resumedAt = now;
    controlled = driving;
    let changed = false, progressed = false;
    if (!run.host && now - gitAt >= 30) {
      gitAt = now;
      try {
        const st = await ctx.run(["git", "-C", run.workdir, "status", "--porcelain=v1", "-z"], 15_000);
        const current = readTask(ctx, task.id);
        const base = current && progressBase({...current, run});
        const names = base ? await ctx.run(["git", "-C", run.workdir, "diff", "--merge-base", "--name-only", "-z", "--end-of-options", base, "--"], 15_000) : undefined;
        if (st.code === 0) {
          // With a base: committed, staged and unstaged paths since it plus untracked ones; otherwise every status entry.
          const based = names?.code === 0, entries = st.stdout.split("\0").filter(Boolean), paths = new Set(based ? names.stdout.split("\0").filter(Boolean) : []);
          let count = 0;
          for (let n = 0; n < entries.length; n++) {
            if (!based) count++; else if (entries[n].startsWith("?? ")) paths.add(entries[n].slice(3));
            if (/^[RC]|^.[RC]/.test(entries[n])) n++; // Renames/copies include the original path too.
          }
          files = based ? paths.size : count;
        }
        if (base) {
          const c = await ctx.run(["git", "-C", run.workdir, "rev-list", "--count", `${base}..HEAD`], 15_000);
          if (c.code === 0) commits = Number(c.stdout.trim()) || 0;
        }
        const next = st.code === 0 ? await workFingerprint(ctx, run.workdir, st) : undefined;
        if (next !== undefined) {
          changed = fingerprint === undefined ? files > 0 || commits > 0 : next !== fingerprint;
          progressed = fingerprint !== undefined && next !== fingerprint;
          fingerprint = next;
        }
      } catch { /* git progress is best effort, including when git is unavailable */ }
    }
    // Edits that were already there when this poller started are not progress, so a resumed poller keeps its window.
    const retrying = await retryLoopVerdict(ctx, task.id, run, now, {watch, watching, windowS: transientRetry, progressed});
    if (retrying) return retrying;
    const p = nextProgress({ now, startedAt: run.startedAt, logBytes: s.stdoutBytes + s.stderrBytes, lastOutputAt: Math.max(s.lastOutputAt ?? 0, s.interactive ? s.report?.at ?? 0 : 0, resumedAt) || null, files, commits, prev, host: run.host, changed }, idleAfter);
    const turnEnded = s.interactive && s.report?.status === "turn-ended";
    const conversation = run.interactionMode === "conversation";
    const needsInput = s.interactive && (s.report?.status === "needs-input" || (!conversation && turnEnded && !controlled && now - Math.max(s.report!.at, s.lastOutputAt ?? 0, p.lastChangeAt ?? 0, resumedAt) >= 120));
    if (needsInput) {
      if (!waiting) {
        waitKey = `needs-input-${task.id}-${crypto.randomUUID()}`;
        remember({waitKey});
        try { await publish(ctx, [{type: "alert", data: {key: waitKey!, level: "warn", title: "Task needs input: attach to answer", body: cleanSummary(s.report!.summary).slice(0, 1000), at: Math.floor(now)}}]); } catch { /* best effort */ }
      }
      p.phase = "needs-input";
    } else if (controlled || turnEnded) p.phase = "working";
    if (waiting && !needsInput && waitKey) {
      try { await publish(ctx, [{type: "alert", data: {key: waitKey, level: "info", title: "Task input resumed", body: "The input wait has cleared", at: Math.floor(now)}}]); } catch { /* best effort */ }
      waitKey = undefined;
      remember({waitKey: null});
    }
    waiting = !!needsInput;
    if (run.takeover) p.phase = "driving";
    // The no-progress backstop needs a readable worktree, and leaves a run alone while a human types in it.
    if (fingerprint !== undefined) p.gitObserved = true;
    if (controlled) p.controlled = true;
    if (p.phase !== prev?.phase || p.controlled !== prev?.controlled || now - writtenAt >= 10) {
      updateTask(ctx, task.id, t => { t.progress = p; });
      writtenAt = now;
    }
    if (conversation) {
      const activity = conversationActivity(s);
      const current = readTask(ctx, task.id);
      if (current?.conversation?.activity !== activity) updateTask(ctx, task.id, t => {
        t.conversation = {...t.conversation, activity, ...(run.agentSession ? {agentSessionId: run.agentSession.id} : {})};
      });
    }
    if (!conversation && p.phase === "idle" && !alerted) {
      alerted = true;
      remember({idleAlertedAt: now});
      try {
        await publish(ctx, [{ type: "alert", data: { key: `idle-${task.id}`, level: "warn", title: "Task is idle", body: `${task.brief.goal.slice(0, 120)}: no output or file changes for ${Math.round(idleSeconds(p, run.startedAt, now) / 60)} min`, at: Math.floor(now) } }]);
      } catch { /* alerts are best effort */ }
    }
    prev = p;
    // Messages for a live session are typed in between turns; delivery is best effort and never breaks supervision.
    if (s.interactive && !run.takeover && !run.host) {
      try { await liveTick(ctx, task, run, s); } catch { /* messages stay pending for the next poll */ }
    }
    return !conversation && !run.takeover && !needsInput && !controlled && !turnEnded && idleSeconds(p, run.startedAt, now) >= idleFail ? "idle" : "continue";
  };
}

/** Shared tail of a fresh or resumed attempt: supervise, collect files, write the legacy log, build the outcome. */
export async function finishRun(ctx: Ctx, cfg: ProviderCfg, task: TaskRecord, run: RunRef, note: string, onPoll?: Parameters<typeof supervise>[0]["onPoll"]): Promise<AttemptOutcome> {
  const host = run.host ? loadStrategy(ctx).hosts[run.host] : undefined;
  if (run.host && (!host || !run.remoteDir)) throw new Error(`remote run ${task.id} has no configured host or run directory`);
  const io = host ? new RemoteRunIO(ctx, host, run.remoteDir!, run.dir) : localRunIO(run.dir);
  const eligible = !run.takeover && advertiseHandover(ctx, task.id, run);
  let end!: SuperviseEnd;
  try {
    end = await supervise({
      io, ...(host ? { pollMs: 5000 } : {}), deadlineMs: ((task.attemptStartedAt ?? run.startedAt) + task.timeoutS) * 1000,
      interactionMode: run.interactionMode, heldOpenForHuman: heldOpenForHuman(ctx, task), runDir: run.host ? undefined : run.dir,
      isStopped: () => readTask(ctx, task.id)?.state === "stopped",
      onPoll: async state => {
        const next = onPoll ? await onPoll(state) : "continue";
        if (eligible && next === "continue") commitHandoverIfRequested(ctx, task.id, run);
        return next;
      },
    });
  } finally { if (eligible) withdrawHandover(ctx, task.id); }
  // A run that exits before the first poll still records its session for the next message turn.
  await discoverAttemptSession(ctx, task, run);
  const agent = cfg.via === "opencode" ? "opencode" : parseRunnerId(cfg.id)?.agent ?? cfg.id;
  if (!run.host && !run.takeover && cfg.session !== "interactive" && agent === "claude-code") {
    const path = join(run.dir, "stdout");
    try {
      const strategy = loadStrategy(ctx);
      const runner = resolveRunner(strategy, cfg.id);
      const account = runner && strategy.accounts[runner.account];
      if (account) {
        const captured = await captureClaudeStreamUsageFile({...ctx, now: Date.now() / 1000}, account, path);
        if (captured) {
          try {
            await readAccountUsage({...ctx, now: Date.now() / 1000}, account,
              Object.values(strategy.runners).filter(r => r.account === account.name), true, false, strategy.hosts);
          } catch { /* The captured cache remains available for the next status refresh. */ }
        }
      }
      const raw = readOutput(run.dir).stdout;
      // The stream is about to be replaced by its result text; keep its numeric usage for token accounting.
      const usage = reduceClaudeStream(raw);
      if (usage) { const file = join(run.dir, USAGE_FILE); rmSync(file, {force: true}); writeFileSync(file, usage, {flag: "wx", mode: 0o600}); }
      const result = claudeResultFromStream(raw);
      if (result !== null) {
        const temp = `${path}.${randomUUID()}.tmp`;
        try {
          writeFileSync(temp, `${result}\n`, {flag: "wx", mode: 0o600});
          renameSync(temp, path);
        } finally {
          try { unlinkSync(temp); } catch (error) { if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error; }
        }
      }
    } catch { /* Keep the original output and task outcome when telemetry is unavailable. */ }
  }
  const out = readOutput(run.dir);
  const exec: ExecResult = { code: end.code, stdout: out.stdout, stderr: out.stderr, timedOut: end.kind === "timeout" };
  if (end.kind === "asked") exec.code = 0;
  if (end.kind === "limit") { exec.code ||= 1; exec.stderr += `\npacer: ${cfg.id} reported a usage limit in its session`; }
  const retrying = end.kind === "provider" ? run.retryBanner ?? readTask(ctx, task.id)?.run?.retryBanner : undefined;
  const retryReason = retrying?.reason ?? "unknown provider error";
  if (end.kind === "provider") {
    exec.code ||= 1;
    exec.stderr += `\npacer: ${cfg.id} kept retrying a provider error for ${Math.round((Date.now() / 1000 - (retrying?.since ?? run.startedAt)) / 60)} min: ${retryReason}`;
  }
  if (end.kind === "idle") exec.stderr += `\npacer: stopped after ${Math.round((loadExec(ctx).idleFailS ?? IDLE_FAIL_S) / 60)} min without output or file changes`;
  if (end.kind === "lost") exec.stderr += host ? `\npacer: host ${host.alias} unreachable or wrapper missing after the contact grace period` : "\npacer: the attempt's wrapper vanished without an exit record";
  if (host && run.lastMessageFile) {
    try {
      const grant = issueConfiguredHostReadFrom(ctx, host.alias, run.remoteDir!, run.dir, "last.md", 0, 262_144);
      const last = await pluginRegistry(ctx).readFromConfiguredHost(ctx, grant);
      if (last.code === 0 && !last.timedOut) writeFileSync(run.lastMessageFile, Buffer.from(last.stdout, "hex"));
    } catch { /* mirrored output remains available */ }
  }
  try {
    (run.takeover ? appendFileSync : writeFileSync)(run.logFile, `$ ${launchArgv(run)}\n--- stdout\n${exec.stdout}\n--- stderr\n${exec.stderr}\n--- exit ${exec.code}${exec.timedOut ? " (timed out)" : ""}\n`);
  } catch { /* the run directory keeps the full record */ }
  if (!run.takeover && !run.host && existsSync(join(run.dir, "takeover.json")) && readTask(ctx, task.id)?.state !== "stopped") {
    return startTakeoverRun(ctx, cfg, task, run, note);
  }
  const interactive = existsSync(join(run.dir, "interactive.json"));
  const signal = interactive ? readReport(run.dir) : null;
  const completed = end.kind === "reported";
  const conversation = run.interactionMode === "conversation";
  const asked = end.kind === "asked" ? readTask(ctx, task.id)?.question?.text : undefined;
  let report = interactive
    ? completed ? signal!.summary : asked !== undefined ? `Asked: ${asked}` : end.kind === "limit" ? `Usage limit reached:\n${sessionLimitExcerpt(cfg.id, sessionLimitText(run.dir)) ?? ""}` : end.kind === "provider" ? `Provider kept retrying: ${retryReason}` : `Interactive session ${end.kind} without an explicit completion report${signal ? `\n\n${signal.summary}` : ""}`
    : tail(claudeStreamReport(agent, exec.stdout) ?? (exec.stdout.trim() || exec.stderr.trim()), REPORT_CHARS);
  if (interactive && !completed && end.kind === "exited" && end.code !== 0) {
    // An agent that dies at start-up (a rejected flag, a broken install) leaves only its terminal output.
    const line = lastErrorLine(`${sessionLimitText(run.dir)}\n${out.stderr}`);
    if (line) report += `\n${LAST_ERROR_PREFIX}${redactEndpointError(line)}`;
  }
  if (interactive) {
    const transcript = transcriptReport(run.dir);
    if (transcript) report += `\n\n${tail(transcript, REPORT_CHARS)}`;
    if (!conversation && !run.takeover && end.kind === "exited" && !completed) exec.stderr += "\npacer: interactive agent exited without an explicit completion report";
  }
  if (conversation) {
    report = transcriptReport(run.dir) || signal?.summary || (end.kind === "exited" ? "Agent session ended" : "Session stopped");
    updateTask(ctx, task.id, t => {
      t.conversation = {...t.conversation, activity: "ended", endReason: end.kind === "stopped" ? "user" : end.kind === "exited" && end.code === 0 ? "agent_exit" : "failure"};
    });
  }
  if (!interactive && run.lastMessageFile && existsSync(run.lastMessageFile)) report = tail(readFileSync(run.lastMessageFile, "utf8").trim(), REPORT_CHARS) || report;
  if (run.takeover) {
    let endedAt = Date.now() / 1000;
    try { endedAt = Number(readFileSync(join(run.dir, "session.ended"), "utf8")) || endedAt; } catch { /* launch failure */ }
    let rawCode = end.code;
    try { rawCode = Number(readFileSync(join(run.dir, "exit"), "utf8")); } catch { /* supervisor result */ }
    const startupFailed = end.kind === "lost" || (end.kind === "exited" && rawCode !== 0 && endedAt - run.startedAt <= 5 && !existsSync(join(run.dir, "session.input")));
    if (startupFailed) { exec.stderr = exec.stderr.trim() || exec.stdout.trim() || "Take over resume failed to start"; exec.code = 127; }
    const failedReport = signal?.status === "failed";
    exec.code = failedReport || startupFailed || end.kind === "timeout" || end.kind === "stopped" ? exec.code || 1 : 0;
    report = failedReport ? signal!.summary : startupFailed ? exec.stderr.trim() || exec.stdout.trim() || "Take over resume failed to start"
      : transcriptReport(run.dir) || (run.agentSession ? sessionTranscript(cfg.via === "opencode" ? "opencode" : parseRunnerId(cfg.id)?.agent ?? cfg.id, run.agentSession.id, withDefaultFolder(ctx, parseRunnerId(cfg.id)?.agent ?? cfg.id, executorEnv(ctx.env, await providerEnv(ctx, cfg).catch(() => ({})), task.id), run.dir), ctx.home) : "") || "You drove this task; the agent left no summary";
    updateTask(ctx, task.id, t => { if (t.takeover) t.takeover.state = "ended"; });
    const result = outcome({...cfg, session:"interactive"}, task.attemptStartedAt ?? run.startedAt, exec, run.logFile, note + report, true);
    result.attempt.limitHit = false;
    return {...result, takeover:true, ...(run.mode === "new" ? {worktree:run.workdir} : {})};
  }
  const result = outcome(interactive ? {...cfg, session: "interactive"} : cfg, run.startedAt, exec, run.logFile, note + report);
  // An interactive agent that exits on its limit error leaves it only in the session transcript.
  if (end.kind === "limit" || (interactive && !conversation && !completed && exec.code !== 0 && !exec.timedOut && !run.host && detectSessionLimit(cfg.id, sessionLimitText(run.dir)))) result.attempt.limitHit = true;
  // A retry loop says nothing about the account's quota: the runner marks the executor broken and moves on.
  if (end.kind === "provider") { result.attempt.limitHit = false; result.attempt.brokenReason = providerRetryingReason(retryReason); }
  if (end.kind !== "provider" && nativeResumeRejected({
    resumed: task.kind === "orchestrate" && task.orchestratorSession?.resume === true && !interactive,
    code: exec.code,
    timedOut: exec.timedOut,
    limitHit: result.attempt.limitHit,
    stdout: exec.stdout,
    stderr: exec.stderr,
    sessionId: task.orchestratorSession?.id,
  })) result.resumeRejected = true;
  return {
    ...result,
    ...(run.mode === "new" ? { worktree: run.host ? `${run.host}:${run.remoteWorktree}` : run.workdir } : {}),
  };
}

/**
 * The executor's base environment: what a new terminal would give the user, except under strict delegation
 * enforcement, whose attempt runs with exactly the service environment its certification checked (no login shell,
 * per-folder tools or login umask; the account folder is the certified one).
 */
const executorBase = (ctx: Ctx, workdir: string): Promise<TerminalEnv> => ctx.env.PACER_ENFORCEMENT_MODE === "strict"
  ? Promise.resolve(strictServiceEnv(ctx.env)) : terminalEnv(ctx.env, {cwd: ctx.home, workdir});

/** Where the executor's base environment came from; names the shell or the reason only, never a value. */
function recordEnvironment(dir: string, base: TerminalEnv): void {
  try { writeFileSync(join(dir, "environment.json"), JSON.stringify(terminalEnvRecord(base)), {mode: 0o600}); }
  catch { /* diagnostics only */ }
}

/** Only a worktree pacer created for the task, under its worktrees root; never an in-place checkout, $HOME or /. */
function pacerTaskWorktree(ctx: Ctx, mode: "current" | "new", folder: string): boolean {
  const real = realpathSafe(folder), rootDir = realpathSafe(taskWorktreesDir(ctx));
  return mode === "new" && real !== "/" && real !== realpathSafe(ctx.home) && real.startsWith(rootDir + "/");
}

/** Claude asks about folder trust before it loads pacer's hooks, so an unattended task would wait unseen. */
export async function preapproveClaudeTrust(ctx: Ctx, env: Record<string, string | undefined>, mode: "current" | "new", folder: string, root?: string): Promise<string> {
  if (!pacerTaskWorktree(ctx, mode, folder)) return "claude folder trust: not pre-approved (only pacer-created task worktrees are); Claude may ask whether to trust this folder\n\n";
  const result = await grantClaudeFolderTrust(claudeConfigFile(env, ctx.home), folder, root)
    .catch(() => ({status: "skipped" as const, reason: "the Claude config file could not be updated"}));
  return result.status === "skipped" ? `claude folder trust: not pre-approved (${result.reason}); Claude may ask whether to trust this folder\n\n` : "";
}

/**
 * The source checkout's MCP answers, read only for a pacer-created task worktree, whose untracked settings.local.json
 * is not in the worktree. An in-place run is left to Claude, which reads that checkout's own answers and may prompt.
 */
export function projectMcpAnswers(ctx: Ctx, env: Record<string, string | undefined>, mode: "current" | "new", folder: string, roots: string[]): McpChoices | {reason: string} {
  if (!pacerTaskWorktree(ctx, mode, folder)) return {reason: "only pacer-created task worktrees are"};
  return projectMcpChoices(claudeConfigFile(env, ctx.home), roots);
}

/** The attempt note when the source checkout's MCP answers are not carried into the run's settings. */
export const mcpNotApproved = (reason: string) => `claude project MCP servers: not pre-approved (${reason}); Claude may ask whether to use this project's MCP servers`;

/** The second run belongs to the original attempt and always uses its worktree. */
async function startTakeoverRun(ctx: Ctx, cfg: ProviderCfg, task: TaskRecord, previous: RunRef, note: string): Promise<AttemptOutcome> {
  const dir = runDir(ctx, task.id, previous.attempt) + "-takeover";
  const run: RunRef = {dir, attempt:previous.attempt, executor:previous.executor, startedAt:Date.now()/1000, mode:previous.mode, workdir:previous.workdir, logFile:previous.logFile, takeover:true};
  try {
    const request = JSON.parse(readFileSync(join(previous.dir, "takeover.json"), "utf8")) as {sessionId:string;at:number;by?:string};
    if (typeof request.sessionId !== "string" || !request.sessionId) throw Error("Take over request has no session id");
    const stored = readTask(ctx,task.id)?.run?.agentSession;
    const savedSession = stored?.id === request.sessionId ? stored : previous.agentSession;
    run.agentSession = {...savedSession, id:request.sessionId, source:savedSession?.source ?? "lookup"};
    await ensureProviderIntegration(ctx, cfg.id);
    const base = await executorBase(ctx, run.workdir);
    note += terminalEnvNote(base);
    const account = await providerEnv(ctx,cfg);
    // Takeover is person-driven interactive; never opt in a run grant here (I3).
    const env = executorEnv(base.env, account, task.id, profileKeys(base));
    const agent = cfg.via === "opencode" ? "opencode" : parseRunnerId(cfg.id)?.agent ?? cfg.id;
    recordDefaultFolder(ctx, agent, account, base);
    if (agent === "codex" && cfg.via !== "opencode") await requireCodexInteractive(ctx,env);
    // Codex resolves linked-worktree trust against the main repository root.
    const trust = agent === "codex" || agent === "claude-code" ? await gitInfo(ctx.run, run.workdir) : null;
    const trustRoot = trust && !("error" in trust) ? trust.main : task.brief.repo;
    if (agent === "claude-code") note += await preapproveClaudeTrust(ctx, env, run.mode, run.workdir, trust && !("error" in trust) ? trust.main : undefined);
    // The user drives a take over, so Claude's own project MCP prompt stays.
    const loginPath = ctx.env.PACER_ENFORCEMENT_MODE === "strict" ? ctx.env.PATH : cachedLoginPath(ctx.env, ctx.home) ?? ctx.env.PATH;
    const identity = isCursorFamily(agent) ? await resolveBuildCli(ctx, loginPath, env, agent, false, true) : undefined;
    const path = identity?.path;
    if (identity?.reason) throw Error(identity.reason);
    if (!compatibleBuildSession(savedSession,agent,identity?.kind)) throw Error(incompatibleTakeover);
    if (identity?.kind) run.agentSession.product = identity.kind;
    const launchCfg = identity?.kind === "grok" ? {...cfg,id:"grok"} : cfg;
    const launch = prepareInteractive(agent,dir,resumeLaunchFor(launchCfg,request.sessionId,run.workdir,dir,trustRoot),{attended:true});
    if (path) launch.argv[0] = path;
    env.PACER_HOME = ctx.pacerHome; env.PACER_RUN_DIR = dir; env.PACER_TRANSCRIPT_REPORT = join(dir,"transcript-report.md");
    mkdirSync(dir,{recursive:true,mode:0o700});
    writeFileSync(join(dir,"argv"),launch.argv.join(" "),{mode:0o600});
    recordEnvironment(dir, base);
    recordRunFolder(dir, ctx, agent, env);
    run.startedAt = Date.now()/1000;
    // Publish before spawn so run-bound reports validate even from a fast CLI.
    updateTask(ctx,task.id,t=>{t.run=run;t.takeover={...t.takeover,state:"driving",at:request.at,sessionId:request.sessionId,...(request.by?{by:request.by}:{})};t.progress={lastOutputAt:null,lastChangeAt:null,files:0,commits:0,logBytes:0,host:"local",...t.progress,phase:"driving",updatedAt:Date.now()/1000};});
    const started = startRun({dir,argv:launch.argv,cwd:run.workdir,env,session:"interactive",takeover:true,umask:terminalUmask(base),keepColor:profileColor(base)});
    if ("error" in started) throw Error(started.error);
    return await finishRun(ctx,cfg,task,run,note,progressPoller(ctx,task,run));
  } catch (e) {
    const message = (e as Error).message;
    updateTask(ctx,task.id,t=>{if(t.takeover)t.takeover.state="ended";});
    try {appendFileSync(previous.logFile, `\n--- takeover launch error\n${message}\n`);}catch{/* full run retained */}
    const result = outcome(cfg,task.attemptStartedAt ?? previous.startedAt,{code:127,stdout:"",stderr:message,timedOut:false},previous.logFile,note+message,true);
    result.attempt.limitHit=false;
    return {...result,takeover:true,...(previous.mode==="new"?{worktree:previous.workdir}:{})};
  }
}

/**
 * Continue a paused attempt (src/tasks/pause.ts): the same attempt, worktree and agent session, in a fresh run
 * directory `<attempt>-resume<n>` so the paused run's output stays. Never a fresh prompt: an agent that cannot
 * resume the session ends the attempt with `sessionLost`.
 */
async function startResumeRun(ctx: Ctx, cfg: ProviderCfg, task: TaskRecord, previous: RunRef): Promise<AttemptOutcome> {
  const session = previous.agentSession!, startedAt = task.attemptStartedAt ?? previous.startedAt;
  // Each resume of the attempt gets its own directory, so every paused segment's output stays.
  let n = 1;
  while (existsSync(`${runDir(ctx, task.id, previous.attempt)}-resume${n}`)) n++;
  const dir = `${runDir(ctx, task.id, previous.attempt)}-resume${n}`;
  const interactive = previous.session === "interactive" || existsSync(join(previous.dir, "interactive.json"));
  const {retryBanner: _banner, waitKey: _wait, idleAlertedAt: _alerted, lastMessageFile: _last, turnResume: _turn, session: _session, ...kept} = previous;
  const run: RunRef = {...kept, dir, startedAt: Date.now() / 1000};
  cfg = {...cfg, session: interactive ? "interactive" : "headless"};
  let note = "", liveAgent: "wrapper" | "orphan" | "held" | undefined;
  const lost = (reason: string): AttemptOutcome => {
    try { appendFileSync(run.logFile, `\n--- session resume failed\n${reason}\n`); } catch { /* the run directory keeps the record */ }
    // No longer waiting for a resume: the runner records this attempt as failed with the reason.
    updateTask(ctx, task.id, t => { if (t.pausedForUpdate?.attempt === run.attempt) t.pausedForUpdate.resumedAt = Date.now() / 1000; });
    const result = outcome(cfg, startedAt, {code: 1, stdout: "", stderr: reason, timedOut: false}, run.logFile, reason, true);
    return {...result, sessionLost: reason, ...(run.mode === "new" ? {worktree: run.workdir} : {})};
  };
  const blocker = (): typeof liveAgent => {
    const latest = readTask(ctx, task.id);
    return readRun(previous.dir).alive ? "wrapper" : runChild(previous.dir) ? "orphan"
      : latest && deliberatelyPaused(latest) && pauseHeld(ctx) ? "held" : undefined;
  };
  liveAgent = blocker();
  if (!liveAgent) try {
    await ensureProviderIntegration(ctx, cfg.id);
    const base = await executorBase(ctx, run.workdir);
    note += terminalEnvNote(base);
    const account = await providerEnv(ctx, cfg);
    const env = executorEnv(base.env, account, task.id, profileKeys(base));
    const agent = cfg.via === "opencode" ? "opencode" : parseRunnerId(cfg.id)?.agent ?? cfg.id;
    if (cfg.via !== "opencode") recordDefaultFolder(ctx, agent, account, base);
    const loginPath = ctx.env.PACER_ENFORCEMENT_MODE === "strict" ? ctx.env.PATH : cachedLoginPath(ctx.env, ctx.home) ?? ctx.env.PATH;
    const identity = isCursorFamily(agent) ? await resolveBuildCli(ctx, loginPath, env, agent, false, true) : undefined;
    if (identity?.reason) throw Error(identity.reason);
    if (!compatibleBuildSession(session, agent, identity?.kind)) throw Error("the installed CLI is a different product from the one that created this session");
    const launchCfg = identity?.kind === "grok" ? {...cfg, id: "grok"} : cfg;
    let launch: Launch;
    if (interactive) {
      if (agent === "codex" && cfg.via !== "opencode") await requireCodexInteractive(ctx, env);
      const trust = agent === "codex" || agent === "claude-code" ? await gitInfo(ctx.run, run.workdir) : null;
      const trustRoot = trust && !("error" in trust) ? trust.main : task.brief.repo;
      if (agent === "claude-code") note += await preapproveClaudeTrust(ctx, env, run.mode, run.workdir, trust && !("error" in trust) ? trust.main : undefined);
      launch = prepareInteractive(agent, dir, resumeLaunchFor(launchCfg, session.id, run.workdir, dir, trustRoot, RESUME_NOTE), {attended: false});
      env.PACER_HOME = ctx.pacerHome; env.PACER_RUN_DIR = dir; env.PACER_TRANSCRIPT_REPORT = join(dir, "transcript-report.md");
    } else launch = resumeHeadlessFor(launchCfg, session.id, RESUME_NOTE, run.workdir, dir, task.id);
    if (identity?.path) launch.argv[0] = identity.path;
    if (env.PACER_ENFORCEMENT_MODE === "strict" && agent === "claude-code") launch = {...launch, argv: strictClaudeLaunch(ctx, launch.argv, dir)};
    mkdirSync(dir, {recursive: true, mode: 0o700});
    writeFileSync(join(dir, "argv"), launch.argv.join(" "), {mode: 0o600});
    recordEnvironment(dir, base);
    if (cfg.via !== "opencode") recordRunFolder(dir, ctx, agent, env);
    if (launch.lastMessageFile) run.lastMessageFile = launch.lastMessageFile;
    run.startedAt = Date.now() / 1000;
    // The agent must be gone before a second one starts in its worktree; recheck right before the spawn.
    // Checked again right before the spawn: paused again meanwhile (held by the pausing service), or an agent is alive.
    liveAgent = blocker();
    if (!liveAgent) {
    // Publish before spawn so run-bound reports validate even from a fast CLI.
    updateTask(ctx, task.id, t => { t.run = run; });
    const started = startRun({interactionMode: task.interactionMode, taskId: task.id, dir, argv: launch.argv, cwd: launch.cwd, stdin: launch.stdin, env,
      ...(interactive ? {session: "interactive" as const} : {}), umask: terminalUmask(base), keepColor: profileColor(base)});
    if ("error" in started) throw Error(started.error);
    const child = processIdentity(started.pid);
    updateTask(ctx, task.id, t => {
      if (t.pausedForUpdate?.attempt === run.attempt) t.pausedForUpdate.resumedAt = Date.now() / 1000;
      t.childPid = started.pid; if (child) t.childIdentity = child; else delete t.childIdentity;
    });
    }
  } catch (e) {
    return lost(`The agent session ${session.id} could not be resumed after the pacer update: ${(e as Error).message}`);
  }
  // Never a second agent: reattach to the one that is still alive; it stays paused, so the sweep resumes it after it exits.
  if (liveAgent === "wrapper") return finishRun(ctx, cfg, task, previous, "", progressPoller(ctx, task, previous));
  // The task is still paused, so the runner records nothing and leaves it to the sweep.
  if (liveAgent) return outcome(cfg, startedAt, {code: 1, stdout: "", stderr: `resume deferred (${liveAgent})`, timedOut: false}, run.logFile, "", true);
  const out = await finishRun(ctx, cfg, task, run, note, progressPoller(ctx, task, run));
  // One attempt from its first start to its end, across every pause.
  out.attempt.startedAt = startedAt;
  if (!interactive && sessionResumeRejected({code: out.exec.code, timedOut: out.exec.timedOut, limitHit: out.attempt.limitHit,
    stdout: out.exec.stdout, stderr: out.exec.stderr, sessionId: session.id}))
    out.sessionLost = `The agent session ${session.id} could not be resumed after the pacer update; the agent reported that the session is gone.\n\n${out.report}`;
  return out;
}

const launchArgv = (run: RunRef) => { try { return readFileSync(join(run.dir, "argv"), "utf8"); } catch { return ""; } };

/** One executor attempt through the executor's own CLI, under the file-backed supervisor. */
export async function runAttempt(ctx: Ctx, cfg: ProviderCfg, task: TaskRecord, onSpawn?: (pid: number) => void): Promise<AttemptOutcome> {
  return withAttemptWork(ctx, task.id, () => runAttemptAdmitted(ctx, cfg, task, onSpawn));
}
async function runAttemptAdmitted(ctx: Ctx, cfg: ProviderCfg, task: TaskRecord, onSpawn?: (pid: number) => void): Promise<AttemptOutcome> {
  const conversation = task.interactionMode === "conversation";
  const ex = loadExec(ctx);
  let choice: LaunchModeChoice = taskLaunchChoice(task) ?? (conversation ? {mode: "interactive", explicit: true} : launchModeFor(cfg, ex, {managed: ctx.env.PACER_ENFORCEMENT_MODE === "strict"}));
  const pendingTurn = conversation ? undefined : task.pendingTurn;
  cfg = {...cfg, session: choice.mode};
  const alias = parseRunnerId(cfg.id)?.host;
  if (alias && choice.mode === "interactive") throw new Error("Remote runners require explicitly configured headless execution");
  if (alias) {
    const out = await runRemoteAttempt(ctx, cfg, task, loadStrategy(ctx).hosts[alias], onSpawn);
    if (choice.fallback) try { appendFileSync(out.attempt.log, `launch mode: headless (${choice.fallback})\n`); } catch { /* the attempt result stands */ }
    return out;
  }
  const dir = tasksDir(ctx);
  mkdirSync(dir, { recursive: true });
  const startedAt = Date.now() / 1000, log = join(dir, `${task.id}.${cfg.id}.log`);
  // Certification covers headless launches only; an explicit interactive runner set after admission must not slip through.
  if (ctx.env.PACER_ENFORCEMENT_MODE === "strict" && choice.mode === "interactive") {
    return outcome(cfg, startedAt, {code: 1, stdout: "", stderr: STRICT_INTERACTIVE_REASON, timedOut: false}, log, STRICT_INTERACTIVE_REASON);
  }
  const git = await gitInfo(ctx.run, task.brief.repo).catch(() => ({ error: "git unavailable" }));
  const top = realpathSafe("error" in git ? task.brief.repo : git.top);
  if (task.worktree && existsSync(task.worktree) && !("error" in git)) {
    const original = await ctx.run(["git", "-C", git.top, "rev-parse", "--path-format=absolute", "--git-common-dir"], 10_000);
    const candidate = await ctx.run(["git", "-C", task.worktree, "rev-parse", "--path-format=absolute", "--git-common-dir"], 10_000);
    if (original.code !== 0 || candidate.code !== 0 || realpathSafe(original.stdout.trim()) !== realpathSafe(candidate.stdout.trim())) {
      const reason = "task worktree no longer belongs to its repository; restore it before retrying";
      return outcome(cfg, startedAt, { code: 1, stdout: "", stderr: reason, timedOut: false }, log, reason);
    }
  }
  const placement = await withLock(ctx,'session-create',async()=>{
  const busy = workspaceBusy(ctx,task.worktree ?? top,task.id);
  let resolved = task.worktree ? reuseWorktreePlacement(task.worktree, task.brief.repo) : resolvePlacement(task, ex.worktree, busy, !("error" in git) && git.dirty);
  let note = "", workdir = task.brief.repo, mode: "current" | "new" = resolved.mode;
  if (mode === "new" && "error" in git) {
    if (conversation) {
      const reason = `Cannot create an isolated conversation: ${git.error}`;
      return outcome(cfg, startedAt, {code: 1, stdout: "", stderr: reason, timedOut: false}, log, reason);
    }
    note = `ran in place: ${git.error}\n\n`; mode = "current"; resolved = { mode: "current", why: resolved.why };
  }
  if ((!!task.worktree && busy) || mode === "current" && (busy || (resolved.why === "strategy default" && !("error" in git) && git.dirty))) {
    const reason = busy ? "another pacer task is running in the current worktree; in-place execution refused" : "current worktree has uncommitted changes";
    return outcome(cfg, startedAt, { code: 1, stdout: "", stderr: reason, timedOut: false }, log, reason);
  }
  if (mode === "current" && listTasksWhere(ctx, {states: ["queued", "running"]}).some(t =>
    t.id !== task.id && t.interactionMode === "conversation" && t.placement?.requested === "current" && realpathSafe(t.brief.repo) === realpathSafe(workdir))) {
    const reason = "Another conversation owns this checkout";
    return outcome(cfg, startedAt, {code: 1, stdout: "", stderr: reason, timedOut: false}, log, reason);
  }
  if (mode === "new" && !("error" in git)) {
    // Retries and fallback attempts retain all committed and uncommitted work.
    const path = taskWorktreePath(ctx, git.top, task.id);
    if (task.worktree && !existsSync(task.worktree)) {
      const reason = "original task worktree is unavailable; restore it before retrying";
      return outcome(cfg, startedAt, { code: 1, stdout: "", stderr: reason, timedOut: false }, log, reason);
    }
    const reused = task.worktree && existsSync(task.worktree) ? task.worktree : undefined;
    const existing = reused ?? (existsSync(path) && (await ctx.run(["git", "-C", git.top, "show-ref", "--verify", "--quiet", `refs/heads/pacer/${task.id}`], 10_000)).code === 0 ? (git.sub ? join(path, git.sub) : path) : undefined);
    if (existing) {
      workdir = existing;
    } else {
      const base = await resolveWorktreeBase(ctx, git.top, task.brief, ex.baseBranch, ex.worktree === "child-of-current" && task.placement?.requested !== "new");
      if ("error" in base) return outcome(cfg, startedAt, { code: 1, stdout: "", stderr: base.error, timedOut: false }, log, base.error);
      const w = await createTaskWorktree(ctx, git, task.id, base.sha);
      if ("error" in w) return outcome(cfg, startedAt, { code: 1, stdout: "", stderr: w.error, timedOut: false }, log, w.error);
      workdir = w.workdir;
      if (git.dirty) note = `note: ${git.top} has uncommitted changes; the task's worktree starts from ${base.base} without them\n\n`;
      updateTask(ctx, task.id, t => { t.baseBranch = base.base; t.baseSha = base.sha; });
    }
  }
  if(workspaceBusy(ctx,workdir,task.id)){
    const reason='another pacer task owns the selected worktree; execution refused';
    return outcome(cfg,startedAt,{code:1,stdout:'',stderr:reason,timedOut:false},log,reason);
  }
  const guard = executorExclusion({ ...ctx, now: Date.now() / 1000 }, existsSync(strategyPath(ctx)) ? loadStrategy(ctx) : undefined, cfg.id);
  if (guard) return outcome(cfg, startedAt, { code: 1, stdout: "", stderr: guard, timedOut: false }, log, guard);
  const attempt = task.attempts.length + 1, rdir = runDir(ctx, task.id, attempt);
  if (mode === "current" && !readTask(ctx, task.id)?.startSha) {
    try {
      const head = await ctx.run(["git", "-C", workdir, "rev-parse", "--verify", "-q", "HEAD"], 10_000);
      const sha = head.stdout.trim();
      if (head.code === 0 && /^[0-9a-f]{40,64}$/.test(sha)) updateTask(ctx, task.id, t => { t.startSha ??= sha; });
    } catch { /* no start commit: progress counts uncommitted changes only */ }
  }
  updateTask(ctx, task.id, t => {
    t.placement = { requested: task.placement?.requested ?? "auto", ...task.placement, mode, why: resolved.why };
    t.worktree = workdir;
  });
  return {workdir,mode,note,rdir,attempt};
  },{staleMs:600000});
  if('exec' in placement)return placement;
  const {workdir,mode,rdir,attempt}=placement;let {note}=placement;
  const brief = conversation ? task.brief.goal : mode === "new"
    ? buildPrompt({ ...task.brief, repo: task.worktree ? `${workdir} (the task worktree; keep its current branch; do not edit ${task.brief.repo} itself)` : `${workdir} (a new git worktree of ${task.brief.repo} on branch pacer/${task.id}; do not edit ${task.brief.repo} itself)` }, task.id, !!ctx.env.PACER_WORK_GRANT, { kind: task.kind })
    : buildPrompt(task.brief, task.id, !!ctx.env.PACER_WORK_GRANT, { kind: task.kind });
  let prompt = brief;
  let turn: ReturnType<typeof claimTurnMessages> = null;
  let launch: ReturnType<typeof launchFor>;
  let env: Record<string, string | undefined>;
  let base: TerminalEnv | undefined;
  let agentSession: RunRef["agentSession"];
  let resumeSession: RunRef["agentSession"];
  try {
    base = await executorBase(ctx, workdir);
    note += terminalEnvNote(base);
    const account = await providerEnv(ctx, cfg);
    env = executorEnv(base.env, account, task.id, profileKeys(base),
      task.kind === "orchestrate" && typeof ctx.env.PACER_RUN_GRANT === "string"
      ? { runGrant: ctx.env.PACER_RUN_GRANT } : undefined);
    const agent = cfg.via === "opencode" ? "opencode" : parseRunnerId(cfg.id)?.agent ?? cfg.id;
    if (cfg.via !== "opencode") recordDefaultFolder(ctx, agent, account, base);
    const loginPath = ctx.env.PACER_ENFORCEMENT_MODE === "strict" ? ctx.env.PATH : cachedLoginPath(ctx.env, ctx.home) ?? ctx.env.PATH;
    const identity = isCursorFamily(agent) ? await resolveBuildCli(ctx, loginPath, env, agent, false, true) : undefined;
    const cursorPath = identity?.path;
    const launchCfg = identity?.kind === "grok" ? {...cfg,id:"grok"} : cfg;
    if (identity) {
      const mismatch = identity.reason;
      if (mismatch) {
        const refused = outcome(cfg, startedAt, { code: 1, stdout: "", stderr: mismatch, timedOut: false }, log, mismatch);
        refused.attempt.brokenReason = mismatch;
        return refused;
      }
    }
    if (choice.fallback) note += `launch mode: headless (${choice.fallback})\n\n`;
    const interactive = cfg.session === "interactive";
    turn = !conversation && task.pendingTurn ? claimTurnMessages(ctx, task) : null;
    if (turn) prompt = renderTurnPrompt(ctx, task, turn.messages, { live: interactive });
    const instructions = interactive && !conversation ? `\n\nInteractive pacer session: completion requires running pacer report --task ${task.id} --outcome done --summary "<result>" (or --outcome failed). Run pacer report with the launch environment unchanged; do not override PACER_HOME or HOME for it. Before asking the user, run pacer report --status needs-input --summary "<question>"; when resuming use --status running. Do not infer completion from the terminal. PACER_RUN_DIR identifies this attempt. You may write a longer Markdown result to $PACER_TRANSCRIPT_REPORT.\n` : "";
    // The session captured when the turn started; the runner has already cleared task.run.
    const orchSession = !conversation && task.kind === "orchestrate" ? task.orchestratorSession : undefined;
    const savedSession = !orchSession && turn && !pendingTurn?.replay
      ? (pendingTurn?.executor === cfg.id ? pendingTurn.session : undefined) ?? (task.run?.executor === cfg.id ? task.run.agentSession : undefined) : undefined;
    const priorSession = compatibleBuildSession(savedSession,agent,identity?.kind) ? savedSession : undefined;
    // Prefill only an id Claude Code headless will actually pass. Other orchestrator
    // runners are not given a session id, and interactive launchFor ignores one.
    const orchProven = !!orchSession && !interactive && cfg.via !== "opencode"
      && (parseRunnerId(cfg.id)?.agent ?? cfg.id) === "claude-code";
    if (orchSession?.id && orchProven) agentSession = { id: orchSession.id, source: "assigned" };
    else if (!orchSession && !interactive && cfg.via !== "opencode") {
      if (priorSession) agentSession = priorSession;
      else if (agent === "claude-code" || identity?.kind === "grok") agentSession = {id:crypto.randomUUID(),source:"assigned"};
      else if (agent === "cursor") {
        try {
          const chat = await execProcess({argv:[cursorPath!,"create-chat"],cwd:workdir,env,timeoutMs:5000});
          const id = chat.stdout.trim();
          if (chat.code === 0 && id && !/\s|[\x00-\x1f\x7f]/.test(id)) agentSession = {id,source:"assigned"};
        } catch { /* best effort: launch unchanged */ }
      }
    }
    if (agentSession && identity?.kind) agentSession = {...agentSession,product:identity.kind};
    // Orchestrator turns resume only the stored id. A title lookup would ignore a fresh launch or a retirement.
    if (!agentSession && cfg.via === "opencode" && !pendingTurn?.replay && turn && task.kind !== "orchestrate") {
      if (priorSession) agentSession = priorSession;
      else {
        const list = await execProcess({argv:["opencode","session","list","--standalone","--format","json","-n","20"], cwd:workdir, env, timeoutMs:5000});
        const sid = list.code === 0 ? parseOpencodeSessions(list.stdout, task.id) : undefined;
        if (sid) agentSession = {id:sid,source:"lookup"};
      }
    }
    // Only a stored or discovered session resumes; a freshly assigned one replays the brief.
    // An orchestrator turn resumes its stored planner session on the same path, never a title match.
    resumeSession = orchSession
      ? (orchProven && orchSession.resume && orchSession.id ? agentSession : undefined)
      : !interactive && turn && task.kind !== "orchestrate"
        ? (priorSession ?? (agentSession?.source === "lookup" ? agentSession : undefined)) : undefined;
    if (conversation) {
      const sessionAgent = cfg.via === "opencode" ? "opencode" : agent;
      const probe = await probeAgentSession(ctx, sessionAgent, env);
      if (probe.reason) throw Error(probe.reason);
      const capabilities = await agentSessionCapabilities(ctx, probe);
      if (!capabilities.interactive) throw Error(capabilities.reason ?? "Interactive sessions are unavailable");
      agentSession = await conversationIdentity(ctx, {...probe, model: cfg.model ?? undefined, sessionId: task.conversation?.agentSessionId,
        taskId: task.id, workspace: workdir, env});
      let request = prompt;
      if (Buffer.byteLength(request) > 32 * 1024) {
        mkdirSync(rdir, {recursive: true, mode: 0o700});
        const path = join(rdir, "prompt.md");
        writeFileSync(path, request, {mode: 0o600});
        request = `Read the request in ${JSON.stringify(path)} and continue this conversation.`;
      }
      launch = await prepareAgentSession(ctx, {...probe, request,
        workspace: workdir, runDir: rdir, ...(task.sessionDraftId ? {attachmentDir: attachmentDirectory(ctx, task.sessionDraftId)} : {}), attachments: resolveAttachments(ctx, task.id), permissionPolicy: "native",
        ...(task.conversation?.agentSessionId ? {sessionId: task.conversation.agentSessionId} : agentSession ? {newSessionId: agentSession.id} : {}), ...(cfg.model ? {model: cfg.model} : {})});
      materializeAgentReporting(rdir, launch, env);
    } else {
      let resumed: ReturnType<typeof resumeHeadlessFor> | undefined;
      if (orchSession) {
        launch = planOrchestratorLaunch(launchCfg, { id: orchSession.id, resume: !!resumeSession }, prompt + (interactive ? instructions : ""),
          workdir, rdir, task.id);
      } else {
        if (resumeSession && !interactive) {
          // No headless resume for this agent: replay the thread in a fresh session instead.
          try { resumed = resumeHeadlessFor(launchCfg, resumeSession.id, prompt, workdir, rdir, task.id); }
          catch { if (agentSession === resumeSession) agentSession = undefined; resumeSession = undefined; }
        }
        launch = resumed ?? launchFor(launchCfg, turn ? [brief, renderReplayThread(ctx, task, turn.messages), prompt, instructions].filter(Boolean).join("\n\n") : prompt + instructions,
          workdir, rdir, task.id, agentSession?.id, "error" in git ? task.brief.repo : git.main);
      }
    }
    if (cursorPath) launch.argv[0] = cursorPath;
    if(env.PACER_ENFORCEMENT_MODE==="strict"&&agent==="claude-code")launch={...launch,argv:strictClaudeLaunch(ctx,launch.argv,rdir)};
    if (interactive) {
      if (agent === "codex" && cfg.via !== "opencode" && !conversation) await requireCodexInteractive(ctx, env);
      // A chat's user answers Claude's trust and MCP prompts; a delegated interactive lane runs unattended, as a task does.
      const attended = conversation && !task.interactive;
      if (agent === "claude-code" && !attended) note += await preapproveClaudeTrust(ctx, env, mode, launch.cwd, "error" in git ? undefined : git.main);
      let mcp: McpChoices | undefined;
      if (agent === "claude-code" && !attended) {
        const answers = projectMcpAnswers(ctx, env, mode, launch.cwd, [task.brief.repo, ...("error" in git ? [] : [git.top, git.main])]);
        if ("reason" in answers) note += `${mcpNotApproved(answers.reason)}\n\n`;
        else mcp = answers;
      }
      launch = prepareInteractive(agent, rdir, launch, {attended, ...(mcp ? {mcp} : {})});
      env.PACER_HOME = ctx.pacerHome;
      env.PACER_RUN_DIR = rdir;
      env.PACER_TRANSCRIPT_REPORT = join(rdir, "transcript-report.md");
    }
  } catch (e) {
    const exec = { code: 127, stdout: "", stderr: (e as Error).message, timedOut: false };
    await Bun.write(log, `--- launch error\n${exec.stderr}\n`);
    return outcome(cfg, startedAt, exec, log, note + exec.stderr);
  }
  mkdirSync(rdir, { recursive: true });
  writeFileSync(join(rdir, "argv"), launch.argv.join(" "));
  if (base) recordEnvironment(rdir, base);
  if (cfg.via !== "opencode") recordRunFolder(rdir, ctx, parseRunnerId(cfg.id)?.agent ?? cfg.id, env);
  const run: RunRef = { interactionMode: task.interactionMode, ...(agentSession ? {agentSession} : {}), dir: rdir, attempt, executor: cfg.id, startedAt, mode, workdir, logFile: log, ...(launch.lastMessageFile ? { lastMessageFile: launch.lastMessageFile } : {}), ...(turn && !resumeSession ? {turnResume: "replayed" as const} : {}) };
  updateTask(ctx, task.id, t => {
    t.run = run;
    if (conversation && agentSession) t.conversation = {...t.conversation, activity: "starting", agentSessionId: agentSession.id};
  });
  const started = startRun({ interactionMode: task.interactionMode, taskId: task.id, dir: rdir, argv: launch.argv, cwd: launch.cwd, stdin: launch.stdin, env, ...(cfg.session === "interactive" ? {session: "interactive" as const} : {}),
    ...(base ? {umask: terminalUmask(base), keepColor: profileColor(base)} : {}) });
  if ("error" in started) {
    const exec = { code: 127, stdout: "", stderr: started.error, timedOut: false };
    return outcome(cfg, startedAt, exec, log, note + started.error);
  }
  try { onSpawn?.(started.pid); } catch { /* the run continues regardless */ }
  return finishRun(ctx, cfg, task, run, note, progressPoller(ctx, task, run));
}

/** Re-attach to an attempt whose pacer runner died (Task 6). */
export async function resumeAttempt(ctx: Ctx, cfg: ProviderCfg, task: TaskRecord): Promise<AttemptOutcome> {
  return withAttemptWork(ctx, task.id, () => resumeAttemptAdmitted(ctx, cfg, task));
}
async function resumeAttemptAdmitted(ctx: Ctx, cfg: ProviderCfg, task: TaskRecord): Promise<AttemptOutcome> {
  if (!task.run) throw new Error(`task ${task.id} has no run to resume`);
  const run = task.run;
  // A paused attempt whose agent is gone continues in its own session; a live one is reattached below.
  const latest = readTask(ctx, task.id);
  // startResumeRun checks the agent process too (an agent can outlive its wrapper) and starts nothing beside it.
  if (latest && pausedForUpdate(latest) && latest.run?.dir === run.dir && !run.host && run.agentSession && !readRun(run.dir).alive)
    return startResumeRun(ctx, cfg, latest, run);
  if (run.takeover && !existsSync(join(run.dir,"pid"))) {
    const dir = runDir(ctx,task.id,run.attempt);
    if (existsSync(join(dir,"takeover.json"))) return startTakeoverRun(ctx,cfg,task,{...run,dir,takeover:false},"");
  }
  // The recorded run, not today's launch mode, decides how this attempt finishes.
  cfg = {...cfg, session: existsSync(join(run.dir, "interactive.json")) ? "interactive" : "headless"};
  const result = await finishRun(ctx, cfg, task, run, "", progressPoller(ctx, task, run));
  if (!run.host || readTask(ctx, task.id)?.state === "stopped") return result;
  const host = loadStrategy(ctx).hosts[run.host];
  await receiveQuestion(ctx,task,host,run);
  if (result.exec.timedOut) return result;
  if (result.exec.code !== 0) {
    // A refused issuance is a failed preflight: keep the result without transferring.
    const preflight = await Promise.resolve().then(() => pluginRegistry(ctx).preflightConfiguredHostAttempt(ctx,
      issueConfiguredHostAttemptPreflight(ctx, task.id, run.attempt))).catch(() => null);
    if (!preflight || preflight.code || preflight.timedOut || !hasCommittedWork(preflight.stdout)) return result;
  }
  // A runner may die after transfer but before recording the attempt. Reuse the
  // review worktree only when its branch matches the recorded transfer.
  const top = await gitInfo(ctx.run, task.brief.repo);
  const review = "error" in top ? undefined : taskWorktreePath(ctx, top.top, task.id);
  if (await transferred(ctx, task) && review && existsSync(review)) {
    result.worktree = review;
    return result;
  }
  const transfer = await transferBack(ctx, task, host, run);
  if (!transfer.ok) {
    result.exec = { ...result.exec, code: result.exec.code || 1, stderr: `${result.exec.stderr}\n${transfer.reason}`.trim() };
    result.attempt.exitCode = result.exec.code;
    result.report = `${transfer.reason}\n\n${result.report}`;
    result.partial = transfer.reason;
  } else {
    result.worktree = transfer.reviewWorktree;
    result.report = `ran on ${host.alias}; fetched ${transfer.branch} (${transfer.commits} commits)\n\n${result.report}`;
  }
  return result;
}
