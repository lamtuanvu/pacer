import { existsSync, statSync, realpathSync } from "node:fs";
import { buildCacheEnabled, buildCacheEnv } from "../exec/build-cache";
import { join } from "node:path";
import { randomUUID } from "node:crypto";
import type { ProviderCfg } from "../config/strategy";
import type { ExecutionCfg } from "../config/execution";
import { parseRunnerId } from "../config/runner-id";
import { STRICT_INTERACTIVE_REASON, planStrictClaudeLaunch } from "../dispatch/enforcement";
import { mcpNotApproved, preapproveClaudeTrust, projectMcpAnswers } from "../exec/direct";
import { EXECUTOR_ARGV_BYTES, INTERACTIVE_PROMPT_BYTES, launchFor, launchModeFor, taskLaunchChoice, promptFileInstruction,
  grokLaunch, providerEnv, resumeHeadlessFor, type Launch, type LaunchModeChoice } from "../exec/launch";
import { planOrchestratorLaunch } from "../exec/orchestrator-launch";
import { CoreError } from "../core/errors";
import { compatibleBuildSession, isCursorFamily, resolveBuildCli } from "../exec/cursor-cli";
import { executorEnv, execProcess } from "../exec/process";
import { cachedLoginPath, profileColor, profileKeys, strictServiceEnv, terminalEnv, terminalEnvNote, terminalUmask } from "../exec/login-env";
import { recordDefaultFolder } from "../exec/account-folder";
import type { McpChoices } from "../exec/claude-trust";
import { claimTurnMessages, renderReplayThread, renderTurnPrompt } from "../messaging/turns";
import { parseOpencodeSessions } from "../session/takeover";
import { planInteractive, requireCodexInteractive } from "../session/reports";
import type { RunRef, TaskRecord } from "../tasks/types";
import type { Ctx } from "../types";
import type { CallResources, ExecutorLaunchFile } from "./authority";

type ExecutablePin = Pick<NonNullable<CallResources["executorClaim"]>["launch"], "executable" | "executableIdentity">;
export function pinOwnedExecutable(selected: string | null): ExecutablePin {
  if (!selected) throw new CoreError("plugin_unavailable", "executor binary is unavailable");
  const executable = realpathSync(selected), stat = statSync(executable);
  if (!stat.isFile() || !(stat.mode & 0o111))
    throw new CoreError("plugin_unavailable", "executor binary is not executable");
  const { dev, ino, size, mtimeMs, mode } = stat;
  return { executable, executableIdentity: { dev, ino, size, mtimeMs, mode } };
}

export type OwnedLaunchPlan = { refused: string; cfg: ProviderCfg } | {
  refused?: undefined; cfg: ProviderCfg; interactive: boolean; note: string; launch: Launch;
  cursorPin?: ExecutablePin; files: ExecutorLaunchFile[]; env: Record<string, string>; umask?: string; keepColor?: string[];
  agentSession?: NonNullable<RunRef["agentSession"]>; turnResume?: "replayed" };

/**
 * The host-side launch for a provider-owned local attempt, built as src/exec/direct.ts builds it: launch mode,
 * terminal environment, message turn and native session, strict guard and interactive settings. Run files are
 * returned for host publication after the empty run-directory claim; nothing is written into the run directory here.
 */
export async function planOwnedLaunch(ctx: Ctx, input: { cfg: ProviderCfg; task: TaskRecord;
  execution: ExecutionCfg; placement: "current" | "new"; workdir: string; dir: string; brief: string;
  repoRoots: string[]; trustRoot?: string }): Promise<OwnedLaunchPlan> {
  const { task, workdir, dir, brief } = input;
  const strict = ctx.env.PACER_ENFORCEMENT_MODE === "strict";
  let choice: LaunchModeChoice = taskLaunchChoice(task) ?? launchModeFor(input.cfg, input.execution, { managed: strict });
  let cfg: ProviderCfg = { ...input.cfg, session: choice.mode };
  // Certification covers headless launches only; an explicit interactive runner set after admission must not slip through.
  if (strict && choice.mode === "interactive") return { refused: STRICT_INTERACTIVE_REASON, cfg };
  // A new worktree does not exist until the provider's placement effect, so only an existing folder adds its tools.
  const base = strict ? strictServiceEnv(ctx.env)
    : await terminalEnv(ctx.env, { cwd: ctx.home, ...(existsSync(workdir) ? { workdir } : {}) });
  let note = terminalEnvNote(base);
  const account = await providerEnv(ctx, cfg);
  const env = executorEnv(base.env, account, task.id, profileKeys(base),
    task.kind === "orchestrate" && typeof ctx.env.PACER_RUN_GRANT === "string"
      ? { runGrant: ctx.env.PACER_RUN_GRANT } : undefined);
  const cache = buildCacheEnv(env, buildCacheEnabled(input.execution), task.brief.repo);
  Object.assign(env, cache);
  const agent = cfg.via === "opencode" ? "opencode" : parseRunnerId(cfg.id)?.agent ?? cfg.id;
  if (cfg.via !== "opencode") recordDefaultFolder(ctx, agent, account, base);
  // Keep the executable grant and create-chat on the same host-selected PATH as routing.
  let cursorPin: ExecutablePin | undefined;
  let product: "cursor" | "grok" | undefined;
  if (isCursorFamily(agent)) {
    const loginPath = strict ? undefined : cachedLoginPath(ctx.env, ctx.home);
    const pins = new Map<string, ExecutablePin>();
    const identity = await resolveBuildCli(ctx, loginPath, {...env, HOME: ctx.home}, agent, false, true, path => {
      const pin = pinOwnedExecutable(path);
      pins.set(pin.executable, pin);
      return pin.executable;
    });
    if (identity.reason) throw new CoreError("invalid_input", identity.reason);
    cursorPin = pins.get(identity.path!);
    product = identity.kind;
  }
  if (choice.fallback) note += `launch mode: headless (${choice.fallback})\n\n`;
  const grok = product === "grok";
  const interactive = cfg.session === "interactive";
  const pendingTurn = task.pendingTurn;
  // Claiming is idempotent for one turn id, so a restart before START sends the same messages once.
  const turn = pendingTurn ? claimTurnMessages(ctx, task) : null;
  const prompt = turn ? renderTurnPrompt(ctx, task, turn.messages, { live: interactive }) : brief;
  const instructions = interactive ? `\n\nInteractive pacer session: completion requires running pacer report --task ${task.id} --outcome done --summary "<result>" (or --outcome failed). Run pacer report with the launch environment unchanged; do not override PACER_HOME or HOME for it. Before asking the user, run pacer report --status needs-input --summary "<question>"; when resuming use --status running. Do not infer completion from the terminal. PACER_RUN_DIR identifies this attempt. You may write a longer Markdown result to $PACER_TRANSCRIPT_REPORT.\n` : "";
  // The session captured when the turn started; the runner has already cleared task.run.
  const orchSession = task.kind === "orchestrate" ? task.orchestratorSession : undefined;
  const savedSession = !orchSession && turn && !pendingTurn?.replay
    ? (pendingTurn?.executor === cfg.id ? pendingTurn.session : undefined) ??
      (task.run?.executor === cfg.id ? task.run.agentSession : undefined) : undefined;
  const priorSession = compatibleBuildSession(savedSession, agent, product) ? savedSession : undefined;
  let agentSession: RunRef["agentSession"];
  // Prefill only an id Claude Code headless will actually pass. A prefilled id stops
  // discovery from adopting some other session, so unproven runners get none.
  const orchProven = !!orchSession && !interactive && cfg.via !== "opencode"
    && (parseRunnerId(cfg.id)?.agent ?? cfg.id) === "claude-code";
  if (orchSession?.id && orchProven) agentSession = { id: orchSession.id, source: "assigned" };
  else if (!orchSession && !interactive && cfg.via !== "opencode") {
    if (priorSession) agentSession = priorSession;
    else if (agent === "claude-code" || grok) agentSession = { id: randomUUID(), source: "assigned" };
    else if (agent === "cursor") {
      try {
        const chat = await execProcess({ argv: [cursorPin!.executable, "create-chat"], cwd: workdir, env, timeoutMs: 5000 });
        const id = chat.stdout.trim();
        if (chat.code === 0 && id && !/\s|[\x00-\x1f\x7f]/.test(id)) agentSession = { id, source: "assigned" };
      } catch { /* best effort: launch unchanged */ }
    }
  }
  if (agentSession && product) agentSession = {...agentSession, product};
  // Orchestrator turns resume only the id the orchestrator stored. A title lookup would
  // resume a retired or switched-away session that still carries this task's title.
  if (!agentSession && cfg.via === "opencode" && !pendingTurn?.replay && turn && task.kind !== "orchestrate") {
    if (priorSession) agentSession = priorSession;
    else {
      const list = await execProcess({ argv: ["opencode", "session", "list", "--standalone", "--format", "json", "-n", "20"],
        cwd: workdir, env, timeoutMs: 5000 });
      const sid = list.code === 0 ? parseOpencodeSessions(list.stdout, task.id) : undefined;
      if (sid) agentSession = { id: sid, source: "lookup" };
    }
  }
  // Only a stored or discovered session resumes; a freshly assigned one replays the brief.
  // An orchestrator turn resumes its stored planner session on the same path, never a title match.
  let resumeSession = orchSession
    ? (orchProven && orchSession.resume && orchSession.id ? agentSession : undefined)
    : !interactive && turn && task.kind !== "orchestrate"
      ? (priorSession ?? (agentSession?.source === "lookup" ? agentSession : undefined)) : undefined;
  let launch: Launch | undefined;
  const files: ExecutorLaunchFile[] = [];
  /** Spill only when this launch would put an oversize prompt on argv (not stdin). */
  const spillIfArgvOverflow = (text: string, built: Launch, rebuild: (short: string) => Launch): Launch => {
    if (!built.argv.some(arg => Buffer.byteLength(arg, "utf8") > EXECUTOR_ARGV_BYTES)) return built;
    files.push({ name: "prompt.md", content: text, mode: 0o600 });
    return rebuild(promptFileInstruction(join(dir, "prompt.md")));
  };
  const freshPrompt = () => turn
    ? [brief, renderReplayThread(ctx, task, turn.messages), prompt, instructions].filter(Boolean).join("\n\n")
    : prompt + instructions;
  if (orchSession) {
    const session = { id: orchSession.id, resume: !!resumeSession };
    const text = resumeSession ? prompt : prompt + instructions;
    launch = spillIfArgvOverflow(text,
      planOrchestratorLaunch(cfg, session, text, workdir, dir, task.id),
      short => planOrchestratorLaunch(cfg, session, short, workdir, dir, task.id));
  } else if (grok) {
    files.push({name: "prompt.md", content: resumeSession ? prompt : freshPrompt(), mode: 0o600});
    launch = grokLaunch(workdir, cfg.model, interactive, join(dir, "prompt.md"), agentSession?.id, !!resumeSession);
  }
  if (!launch && resumeSession && !interactive) {
    // No headless resume for this agent: replay the thread in a fresh session instead.
    try {
      launch = spillIfArgvOverflow(prompt, resumeHeadlessFor(cfg, resumeSession.id, prompt, workdir, dir, task.id),
        short => resumeHeadlessFor(cfg, resumeSession!.id, short, workdir, dir, task.id));
    } catch { if (agentSession === resumeSession) agentSession = undefined; resumeSession = undefined; }
  }
  if (!launch) {
    let text = freshPrompt();
    // Interactive launchFor also writes prompt.md itself above INTERACTIVE_PROMPT_BYTES;
    // pre-spill into host-published files so the empty-claim path stays clean.
    // Headless: spill only when argv would exceed EXECUTOR_ARGV_BYTES (claude/cursor/agy/
    // opencode). Codex headless carries the prompt on stdin (262144) and must not convert
    // ordinary long briefs into "read this file".
    if (interactive && Buffer.byteLength(text, "utf8") > INTERACTIVE_PROMPT_BYTES) {
      files.push({ name: "prompt.md", content: text, mode: 0o600 });
      text = promptFileInstruction(join(dir, "prompt.md"));
    }
    launch = launchFor(cfg, text, workdir, dir, task.id, agentSession?.id, input.trustRoot ?? workdir);
    if (!interactive) {
      launch = spillIfArgvOverflow(text, launch,
        short => launchFor(cfg, short, workdir, dir, task.id, agentSession?.id, input.trustRoot ?? workdir));
    }
  }
  if (strict && agent === "claude-code") {
    const guarded = planStrictClaudeLaunch(ctx, launch.argv, dir);
    launch = { ...launch, argv: guarded.argv };
    files.push(guarded.file);
  }
  if (interactive) {
    if (agent === "codex" && cfg.via !== "opencode") await requireCodexInteractive(ctx, env);
    // A delegated interactive lane runs unattended, as a task does.
    let mcp: McpChoices | undefined;
    if (agent === "claude-code") {
      note += await preapproveClaudeTrust(ctx, env, input.placement, launch.cwd, input.trustRoot);
      const answers = projectMcpAnswers(ctx, env, input.placement, launch.cwd, input.repoRoots);
      if ("reason" in answers) note += `${mcpNotApproved(answers.reason)}\n\n`;
      else mcp = answers;
    }
    const planned = planInteractive(agent, dir, launch, { attended: false, ...(mcp ? { mcp } : {}) });
    launch = planned.launch;
    files.push(...planned.files);
    env.PACER_HOME = ctx.pacerHome;
    env.PACER_RUN_DIR = dir;
    env.PACER_TRANSCRIPT_REPORT = join(dir, "transcript-report.md");
  }
  const umask = terminalUmask(base), keepColor = profileColor(base);
  return { cfg, interactive, note, launch, files, ...(cursorPin ? {cursorPin} : {}),
    env: Object.fromEntries(Object.entries(env).filter((entry): entry is [string, string] => entry[1] !== undefined)),
    ...(umask ? { umask } : {}), ...(keepColor.length ? { keepColor } : {}),
    ...(agentSession ? { agentSession } : {}), ...(turn && !resumeSession ? { turnResume: "replayed" as const } : {}) };
}
