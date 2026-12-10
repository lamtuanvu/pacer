// Pause, update, resume (ADR 0034 decision 7): a paused task keeps its attempt, worktree and agent session.
import { expect, test } from "bun:test";
import { chmodSync, existsSync, mkdirSync, readFileSync, utimesSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fakeCtx, gitRepo, realRun, tmpDir } from "./helpers";
import { createTask, listTasksWhere, readTask, updateTask } from "../src/tasks/store";
import { runTask, type RunnerDeps } from "../src/tasks/runner";
import { runAttempt, runDir } from "../src/exec/direct";
import { resumeAtStart, superviseTask } from "../src/tasks/api";
import { MAX_RESUMES, PAUSE_HOLD_S, PAUSE_WAIT_DEFAULT_S, RESUME_NOTE, clearPauseHold, pauseHeld, pauseRunningWork, resumePlan } from "../src/tasks/pause";
import { ownProcessIdentity } from "../src/tasks/process-identity";
import { ensureAdmission, releaseReservation } from "../src/tasks/admission";
import { withDesktopCoordinator } from "../src/tasks/admission-coordinator";
import { readRun, startRun } from "../src/supervisor/run";
import { validateStrategy } from "../src/config/strategy";
import { callOp } from "../src/api/ops";
import { assertCallerCanInvoke, UPGRADE_REFUSAL } from "../src/api/caller-policy";
import { resumeLaunchFor } from "../src/exec/launch";
import type { Ctx } from "../src/types";

const SID = "0199aaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
const canInspectProcesses = (() => { try { return Bun.spawnSync(["ps", "-p", String(process.pid)]).exitCode === 0; } catch { return false; } })();

/** Headless codex: a first launch prints its session and works until stopped; `exec resume` finishes (or refuses). */
const CODEX = `#!/bin/sh
echo "$@" >> "$FAKE_LOG/argv"
pwd >> "$FAKE_LOG/cwd"
out=""; prev=""; sid=""
for a in "$@"; do [ "$prev" = "-o" ] && out="$a"; prev="$a"; case "$a" in ????????-????-????-????-????????????) sid="$a";; esac; done
case "$*" in
  *"exec resume"*)
    cat > "$FAKE_LOG/resume-stdin"
    if [ -f "$FAKE_LOG/reject" ]; then echo "Error: no session found with id $sid" >&2; exit 1; fi
    echo "RESUMED REPORT" > "$out"; exit 0;;
  *" resume "*)
    for a in "$@"; do last="$a"; done; printf '%s' "$last" > "$FAKE_LOG/interactive-prompt"
    bun "$PACER_TEST_CLI" report --task "$(basename "$(dirname "$PACER_RUN_DIR")")" --outcome done --summary "resumed interactive"; exit 0;;
esac
[ -t 0 ] || cat > /dev/null
# An interactive run learns its session from the agent's identity hook.
[ -n "$PACER_RUN_DIR" ] && printf '%s' "${SID}" > "$PACER_RUN_DIR/agent-session-id"
echo "session id: ${SID}"
echo "session id: ${SID}" >&2
exec sleep 30
`;

function setup(o: { launch?: "headless" | "interactive"; executor?: string } = {}) {
  const bin = tmpDir(), log = tmpDir();
  writeFileSync(join(bin, "codex"), CODEX); chmodSync(join(bin, "codex"), 0o755);
  const cli = join(import.meta.dir, "..", "src", "cli.ts");
  const ctx = fakeCtx({ now: Date.now() / 1000, run: realRun, env: { PATH: `${bin}:${process.env.PATH}`, HOME: process.env.HOME, FAKE_LOG: log, PACER_TEST_CLI: cli } });
  const priorRun = ctx.run;
  ctx.run = (argv, ms, options) => argv.join(" ") === "codex --version" ? Promise.resolve({ code: 0, stdout: "codex-cli 0.162.1", stderr: "" }) : priorRun(argv, ms, options);
  mkdirSync(ctx.pacerHome, { recursive: true });
  const launch = o.launch ?? "headless";
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), `planner: claude-code\nproviders: {claude-code: {}, codex: {}, agy: {}}\nexecution: {launch_mode: ${launch}}\n`);
  const strategy = validateStrategy({ planner: "claude-code", providers: { "claude-code": {}, codex: {}, agy: {} }, execution: { launch_mode: launch } }, "/x");
  const spawned: string[] = [];
  const deps: RunnerDeps = {
    loadStrategy: () => strategy,
    computeStatus: async c => ({ generatedAt: c.now, strategy: "default", planner: "claude-code", mode: "normal", disabled: false, calendarPace: true,
      providers: ["codex"].map(id => ({ id, usage: "quota", windows: [], binding: null, verdict: "ON_PACE", installed: true, stale: false })),
      executors: { ranked: [], excluded: [] } }) as never,
    runAttempt,
    verifyRepo: async () => ({ files: "(no changes)" }),
  };
  const repo = gitRepo();
  const task = createTask(ctx, { brief: { goal: "write add(a,b)", repo }, kind: "feature", requestedExecutor: o.executor ?? "codex", timeoutS: 120 });
  const spawn = (_c: Ctx, id: string) => { spawned.push(id); return 1; };
  return { ctx, log, deps, task, spawned, spawn };
}

async function until<T>(read: () => T | undefined | false, ms = 15_000): Promise<T> {
  const deadline = Date.now() + ms;
  for (;;) {
    const value = read();
    if (value) return value;
    if (Date.now() > deadline) throw new Error("timed out");
    await Bun.sleep(50);
  }
}

/** Start the task's first attempt and pause it once its agent session is on record. */
async function startAndPause(s: ReturnType<typeof setup>) {
  const first = runTask(s.ctx, s.task.id, s.deps);
  const run = await until(() => { const t = readTask(s.ctx, s.task.id); return t?.run?.agentSession && readRun(t.run.dir).alive ? t.run : undefined; });
  // The runner notices its agent ended on its next poll (every 2 s), so pause gets the production wait.
  const paused = await pauseRunningWork({ ...s.ctx, now: Date.now() / 1000 }, PAUSE_WAIT_DEFAULT_S);
  expect(paused).toEqual({ paused: [s.task.id], still_running: [] });
  const after = await first;
  // Reported paused only once its runner is gone too: nothing can be preparing a launch.
  expect(after.runnerPid).toBeUndefined();
  return { run, after };
}

/** What a new service does at start, or work.resume: the pause hold of the service that paused the work ends. */
const endHold = (ctx: Ctx) => { expect(clearPauseHold(ctx)).toBe(true); };

test.skipIf(!canInspectProcesses)("a paused task stays running with its run and session; no attempt or stop is recorded; pause is idempotent", async () => {
  const s = setup();
  const { run, after } = await startAndPause(s);
  expect(after.state).toBe("running");
  expect(after.attempts).toHaveLength(0);
  expect(after.stopPending).toBeUndefined();
  expect(after.result).toBeUndefined();
  expect(after.runnerPid).toBeUndefined();
  expect(after.run).toMatchObject({ dir: run.dir, attempt: 1, agentSession: { id: SID } });
  expect(after.pausedForUpdate).toMatchObject({ attempt: 1, resumes: 0 });
  expect(after.pausedForUpdate?.resumedAt).toBeUndefined();
  expect(await pauseRunningWork(s.ctx, 0)).toEqual({ paused: [s.task.id], still_running: [] });
  expect(readTask(s.ctx, s.task.id)!.attempts).toHaveLength(0);
}, 30_000);

test.skipIf(!canInspectProcesses)("a paused headless task resumes the same session, worktree and attempt with the resume note", async () => {
  const s = setup();
  const { run, after } = await startAndPause(s);
  endHold(s.ctx);
  const supervised = await superviseTask(s.ctx, s.task.id, s.spawn);
  expect(supervised?.state).toBe("running");
  expect(s.spawned).toEqual([s.task.id]);
  // A deliberate pause is not a crash: it does not count toward the resume limit.
  expect(readTask(s.ctx, s.task.id)!.pausedForUpdate).toMatchObject({ attempt: 1, resumes: 0 });
  await superviseTask({ ...s.ctx, now: s.ctx.now + 30 }, s.task.id, s.spawn);
  expect(s.spawned).toHaveLength(1); // throttled like relaunch
  const done = await runTask(s.ctx, s.task.id, s.deps);
  expect(done.state).toBe("done");
  expect(done.attempts).toHaveLength(1);
  expect(done.run).toMatchObject({ attempt: 1, workdir: run.workdir, agentSession: { id: SID }, dir: `${runDir(s.ctx, s.task.id, 1)}-resume1` });
  expect(done.pausedForUpdate).toBeUndefined();
  // The attempt spans its first start to its end, not only the resumed segment.
  expect(done.attempts[0]!.startedAt).toBe(after.attemptStartedAt!);
  expect(done.result?.report).toContain("RESUMED REPORT");
  const argv = readFileSync(join(s.log, "argv"), "utf8").trim().split("\n");
  expect(argv).toHaveLength(2);
  expect(argv[1]).toContain(`exec resume`);
  expect(argv[1]).toContain(SID);
  expect(readFileSync(join(s.log, "resume-stdin"), "utf8")).toBe(RESUME_NOTE);
  const cwd = readFileSync(join(s.log, "cwd"), "utf8").trim().split("\n");
  expect(cwd[1]).toBe(cwd[0]);
  // The paused run's output stays in its own directory.
  expect(existsSync(join(run.dir, "stdout"))).toBe(true);
}, 30_000);

test.skipIf(!canInspectProcesses)("an agent that rejects its session fails the task with that reason, never a fresh start", async () => {
  const s = setup();
  await startAndPause(s);
  endHold(s.ctx);
  writeFileSync(join(s.log, "reject"), "");
  await superviseTask(s.ctx, s.task.id, s.spawn);
  const done = await runTask(s.ctx, s.task.id, s.deps);
  expect(done.state).toBe("failed");
  expect(done.result?.report).toContain("could not be resumed");
  expect(done.attempts).toHaveLength(1);
  const argv = readFileSync(join(s.log, "argv"), "utf8").trim().split("\n");
  expect(argv).toHaveLength(2); // the resume, and no third launch from the top
}, 30_000);

test.skipIf(!canInspectProcesses)("a paused interactive task resumes its session in a terminal and reports from the resumed run", async () => {
  const s = setup({ launch: "interactive" });
  const { run } = await startAndPause(s);
  expect(existsSync(join(run.dir, "interactive.json"))).toBe(true);
  endHold(s.ctx);
  await superviseTask(s.ctx, s.task.id, s.spawn);
  const done = await runTask(s.ctx, s.task.id, s.deps);
  expect(done.state).toBe("done");
  expect(done.attempts).toHaveLength(1);
  expect(done.run).toMatchObject({ attempt: 1, workdir: run.workdir, agentSession: { id: SID }, dir: `${runDir(s.ctx, s.task.id, 1)}-resume1` });
  expect(done.result?.report).toContain("resumed interactive");
  expect(readFileSync(join(s.log, "interactive-prompt"), "utf8")).toBe(RESUME_NOTE);
}, 40_000);

/** A running task whose runner is gone, with a run directory whose agent was killed or exited. */
async function orphan(o: { session?: boolean; exit?: boolean; alive?: boolean; executor?: string } = {}) {
  const s = setup({ executor: o.executor ?? "codex" });
  const executor = o.executor ?? "codex";
  const dir = runDir(s.ctx, s.task.id, 1), startedAt = Date.now() / 1000;
  startRun({ dir, argv: ["sh", "-c", o.exit ? "exit 3" : "sleep 30"], cwd: s.task.brief.repo, env: { PATH: process.env.PATH } });
  updateTask(s.ctx, s.task.id, x => {
    x.state = "running"; x.runnerPid = 2 ** 22 + 12345; x.executor = executor; x.backend = "direct"; x.attemptStartedAt = startedAt;
    x.run = { dir, attempt: 1, executor, startedAt, mode: "current", workdir: s.task.brief.repo, logFile: join(s.ctx.pacerHome, "tasks", `${s.task.id}.${executor}.log`),
      ...(o.session === false ? {} : { agentSession: { id: SID, source: "header" as const } }) };
  });
  if (o.exit) await until(() => readRun(dir).exit !== null);
  else if (!o.alive) { process.kill(-readRun(dir).pid!, "SIGKILL"); await until(() => !readRun(dir).alive); }
  return { ...s, dir };
}

test("a crash that left no live agent and no exit record resumes the recorded session, without a marker beforehand", async () => {
  const s = await orphan();
  expect(readTask(s.ctx, s.task.id)!.pausedForUpdate).toBeUndefined();
  expect((await superviseTask(s.ctx, s.task.id, s.spawn))?.state).toBe("running");
  expect(s.spawned).toEqual([s.task.id]);
  expect(readTask(s.ctx, s.task.id)!.pausedForUpdate).toMatchObject({ attempt: 1, resumes: 1 });
});

test("a crash without a recorded session still fails as before", async () => {
  const s = await orphan({ session: false });
  expect((await superviseTask(s.ctx, s.task.id, s.spawn))?.state).toBe("failed");
  expect(s.spawned).toEqual([]);
});

test("a crashed run that recorded its exit is reattached to record that outcome, not resumed", async () => {
  const s = await orphan({ exit: true });
  expect((await superviseTask(s.ctx, s.task.id, s.spawn))?.state).toBe("running");
  expect(s.spawned).toEqual([s.task.id]);
  expect(readTask(s.ctx, s.task.id)!.pausedForUpdate).toBeUndefined();
});

test("after the crash-resume limit the attempt fails, saying the agent kept stopping", async () => {
  const s = await orphan();
  updateTask(s.ctx, s.task.id, x => { x.pausedForUpdate = { at: 1, attempt: 1, resumes: MAX_RESUMES, resumedAt: 2 }; });
  const t = await superviseTask(s.ctx, s.task.id, s.spawn);
  expect(t?.state).toBe("failed");
  expect(t?.result?.report).toContain("The agent kept stopping unexpectedly");
  expect(t?.result?.report).not.toContain("runner exited unexpectedly");
  expect(t?.pausedForUpdate).toBeUndefined();
  expect(s.spawned).toEqual([]);
});

test("deliberate pauses never count toward the limit; crash resumes do", async () => {
  const s = await orphan();
  // Paused by work.pause many times during one long attempt: still resumed, count unchanged.
  updateTask(s.ctx, s.task.id, x => { x.pausedForUpdate = { at: 1, attempt: 1, resumes: MAX_RESUMES + 3 }; });
  expect((await superviseTask(s.ctx, s.task.id, s.spawn))?.state).toBe("running");
  expect(s.spawned).toEqual([s.task.id]);
  expect(readTask(s.ctx, s.task.id)!.pausedForUpdate).toMatchObject({ resumes: MAX_RESUMES + 3 });
  expect(readTask(s.ctx, s.task.id)!.pausedForUpdate!.crash).toBeUndefined();
  // A crash after that resume counts once.
  const c = await orphan();
  expect((await superviseTask(c.ctx, c.task.id, c.spawn))?.state).toBe("running");
  expect(readTask(c.ctx, c.task.id)!.pausedForUpdate).toMatchObject({ resumes: 1, crash: true });
});

test("a live agent is never resumed over: the sweep reattaches to it instead", async () => {
  const s = await orphan({ alive: true });
  updateTask(s.ctx, s.task.id, x => { x.pausedForUpdate = { at: 1, attempt: 1, resumes: 0 }; });
  const t = readTask(s.ctx, s.task.id)!;
  expect(resumePlan(s.ctx, t, { alive: true, exit: null })).toBeNull();
  await superviseTask(s.ctx, s.task.id, s.spawn);
  expect(s.spawned).toEqual([s.task.id]); // relaunch() reattaches; the marker's resume count is untouched
  expect(readTask(s.ctx, s.task.id)!.pausedForUpdate).toMatchObject({ resumes: 0 });
  process.kill(-readRun(s.dir).pid!, "SIGKILL");
});

test("a paused agent without native resume is retried once with the resume note", async () => {
  const s = await orphan({ executor: "agy" });
  updateTask(s.ctx, s.task.id, x => { x.pausedForUpdate = { at: 1, attempt: 1, resumes: 0 }; });
  const t = await superviseTask(s.ctx, s.task.id, s.spawn);
  expect(t?.state).toBe("failed");
  expect(t?.result?.report).toContain("cannot resume its agent session");
  expect(t?.attempts).toHaveLength(1);
  const retry = listTasksWhere(s.ctx).find(x => x.retryOf === s.task.id);
  expect(retry).toBeDefined();
  expect(JSON.stringify(retry!.brief)).toContain(RESUME_NOTE);
  await superviseTask(s.ctx, s.task.id, s.spawn);
  expect(listTasksWhere(s.ctx).filter(x => x.retryOf === s.task.id)).toHaveLength(1);
});

test("a crashed agent without native resume keeps today's failure", async () => {
  const s = await orphan({ executor: "agy" });
  expect((await superviseTask(s.ctx, s.task.id, s.spawn))?.state).toBe("failed");
  expect(listTasksWhere(s.ctx).some(x => x.retryOf === s.task.id)).toBe(false);
});

test("work.pause validates wait_s, reports nothing to pause, and is refused for executor callers", async () => {
  const ctx = fakeCtx();
  mkdirSync(ctx.pacerHome, { recursive: true });
  expect(await callOp(ctx, "work.pause", { wait_s: 0 })).toEqual({ paused: [], still_running: [] });
  await expect(callOp(ctx, "work.pause", { wait_s: 31 })).rejects.toThrow();
  expect(() => assertCallerCanInvoke({ ...ctx, env: { ...ctx.env, PACER_ROLE: "executor" } }, "work.pause", {})).toThrow(UPGRADE_REFUSAL);
});

test("interactive session resume passes the note as the first message for each native agent", () => {
  const cfg = (id: string, via: "opencode" | null = null) => ({ id, via, model: null } as never);
  expect(resumeLaunchFor(cfg("claude-code"), SID, "/w", "/r", "/w", RESUME_NOTE).argv.slice(-4)).toEqual(["--resume", SID, "--", RESUME_NOTE]);
  expect(resumeLaunchFor(cfg("codex"), SID, "/w", "/r", "/w", RESUME_NOTE).argv.slice(-2)).toEqual([SID, RESUME_NOTE]);
  expect(resumeLaunchFor(cfg("cursor"), SID, "/w", "/r", "/w", RESUME_NOTE).argv.slice(-4)).toEqual(["--resume", SID, "--", RESUME_NOTE]);
  expect(resumeLaunchFor(cfg("grok"), SID, "/w", "/r", "/w", RESUME_NOTE).argv.slice(-2)).toEqual(["--", RESUME_NOTE]);
  expect(resumeLaunchFor(cfg("x", "opencode"), SID, "/w", "/r", "/w", RESUME_NOTE).argv.slice(-4)).toEqual(["--session", SID, "--prompt", RESUME_NOTE]);
  // Without a note (takeover) the argv is unchanged.
  expect(resumeLaunchFor(cfg("claude-code"), SID, "/w", "/r").argv.at(-1)).toBe(SID);
});

test.skipIf(!canInspectProcesses)("the production owned launch path pauses without an attempt and resumes the same session", async () => {
  const { loadStrategy } = await import("../src/config/strategy");
  const { defaultHooks } = await import("../src/classify/hooks");
  const { eligibility } = await import("./fixtures/eligibility");
  const home = tmpDir(), pacerHome = join(home, ".pacer"), repo = join(home, "repo"), bin = join(home, "bin"), log = tmpDir();
  for (const dir of [pacerHome, repo, bin]) mkdirSync(dir, { recursive: true, mode: 0o700 });
  writeFileSync(join(pacerHome, "strategy.yaml"), "planner: claude-code\nproviders: {claude-code: {}, codex: {}}\nexecution: {worktree: current, launch_mode: headless}\n", { mode: 0o600 });
  const executable = join(bin, "codex");
  writeFileSync(executable, CODEX, { mode: 0o700 });
  Bun.spawnSync(["git", "init", "-q", "-b", "main"], { cwd: repo });
  Bun.spawnSync(["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-q", "--allow-empty", "-m", "init"], { cwd: repo });
  const ctx = fakeCtx({ home, pacerHome, run: realRun, env: { PATH: `${bin}:${process.env.PATH}`, FAKE_LOG: log }, which: name => name === "codex" ? executable : null });
  const task = createTask(ctx, { brief: { goal: "fixture", repo }, kind: null, requestedExecutor: "codex", timeoutS: 120, placement: { requested: "current" } });
  const deps: RunnerDeps = {
    loadStrategy,
    computeStatus: async () => ({ generatedAt: ctx.now, strategy: "default", planner: "claude-code", mode: "normal", disabled: false, calendarPace: true, accounts: [],
      providers: ["claude-code", "codex"].map(id => ({ id, eligibility: eligibility(), usage: "quota" as const, windows: [], binding: null, verdict: "ON_PACE" as const, installed: true, stale: false })),
      executors: { ranked: [], excluded: [] } }),
    hooks: { ...defaultHooks, taskKind: async () => "research" },
    verifyRepo: async () => ({ files: "(no changes)" }),
  };
  const first = runTask(ctx, task.id, deps);
  const run = await until(() => { const t = readTask(ctx, task.id); return t?.executorProvider === "pacer-exec-direct" && t.run?.agentSession && readRun(t.run.dir).alive ? t.run : undefined; });
  expect(await pauseRunningWork({ ...ctx, now: Date.now() / 1000 }, PAUSE_WAIT_DEFAULT_S)).toEqual({ paused: [task.id], still_running: [] });
  const paused = await first;
  expect(paused).toMatchObject({ state: "running", executorProvider: "pacer-exec-direct", pausedForUpdate: { attempt: 1, resumes: 0 } });
  expect(paused.attempts).toHaveLength(0);
  expect(paused.stopPending).toBeUndefined();
  endHold(ctx);
  const spawned: string[] = [];
  await superviseTask(ctx, task.id, (_c, id) => { spawned.push(id); return 1; });
  expect(spawned).toEqual([task.id]);
  const done = await runTask(ctx, task.id, deps);
  expect(done.state).toBe("done");
  expect(done.attempts).toHaveLength(1);
  expect(done.run).toMatchObject({ attempt: 1, workdir: run.workdir, agentSession: { id: SID }, dir: `${runDir(ctx, task.id, 1)}-resume1` });
  const argv = readFileSync(join(log, "argv"), "utf8").trim().split("\n");
  expect(argv).toHaveLength(2);
  expect(argv[1]).toContain(`exec resume`);
  expect(argv[1]).toContain(SID);
}, 40_000);

// --- B1: the service that paused work does not resume it itself ---------------------------------------------------

test.skipIf(!canInspectProcesses)("right after work.pause the pausing service's sweep and start pass spawn nothing and fail nothing", async () => {
  const s = setup();
  await startAndPause(s);
  expect(pauseHeld(s.ctx)).toBe(true);
  for (const later of [0, 5, 61, 120]) {
    const t = await superviseTask({ ...s.ctx, now: Date.now() / 1000 + later }, s.task.id, s.spawn);
    expect(t?.state).toBe("running");
  }
  await resumeAtStart({ ...s.ctx, now: Date.now() / 1000 }, s.spawn); // this service's own hold is not released
  expect(s.spawned).toEqual([]);
  expect(readTask(s.ctx, s.task.id)!.pausedForUpdate).toMatchObject({ attempt: 1, resumes: 0 });
  expect(readTask(s.ctx, s.task.id)!.attempts).toHaveLength(0);
}, 30_000);

/** A hold written by another service: identity of a process that no longer runs (the service before an update). */
function foreignHold(ctx: Ctx, deadline = Date.now() / 1000 + PAUSE_HOLD_S) {
  const own = ownProcessIdentity()!;
  mkdirSync(join(ctx.pacerHome, "state"), { recursive: true });
  writeFileSync(join(ctx.pacerHome, "state", "work-pause.json"), JSON.stringify({ identity: { ...own, pid: own.pid + 1, birth: "1:0" }, at: 1, deadline }), { mode: 0o600 });
}
function ownHold(ctx: Ctx, deadline: number) {
  mkdirSync(join(ctx.pacerHome, "state"), { recursive: true });
  writeFileSync(join(ctx.pacerHome, "state", "work-pause.json"), JSON.stringify({ identity: ownProcessIdentity(), at: 1, deadline }), { mode: 0o600 });
}
const pausedOrphan = async () => {
  const s = await orphan();
  updateTask(s.ctx, s.task.id, x => { x.pausedForUpdate = { at: 1, attempt: 1, resumes: 0 }; });
  return s;
};

test("a new service (another identity) releases the hold at start and resumes the paused work", async () => {
  const s = await pausedOrphan();
  foreignHold(s.ctx);
  await resumeAtStart(s.ctx, s.spawn);
  expect(existsSync(join(s.ctx.pacerHome, "state", "work-pause.json"))).toBe(false);
  expect(s.spawned).toEqual([s.task.id]);
});

test("the start pass resumes crashed work and keeps its own hold", async () => {
  const crashed = await orphan();
  await resumeAtStart(crashed.ctx, crashed.spawn);
  expect(crashed.spawned).toEqual([crashed.task.id]);
  const held = await pausedOrphan();
  ownHold(held.ctx, Date.now() / 1000 + 60);
  await resumeAtStart(held.ctx, held.spawn);
  expect(held.spawned).toEqual([]);
  expect(existsSync(join(held.ctx.pacerHome, "state", "work-pause.json"))).toBe(true);
});

test("work.resume ends this service's hold and resumes at once", async () => {
  const s = await pausedOrphan();
  ownHold(s.ctx, Date.now() / 1000 + 60);
  expect((await superviseTask(s.ctx, s.task.id, s.spawn))?.state).toBe("running");
  expect(s.spawned).toEqual([]);
  expect(await callOp(s.ctx, "work.resume", {}, { spawnRunner: s.spawn })).toEqual({ held: true });
  expect(s.spawned).toEqual([s.task.id]);
  expect(() => assertCallerCanInvoke({ ...s.ctx, env: { ...s.ctx.env, PACER_ROLE: "executor" } }, "work.resume", {})).toThrow(UPGRADE_REFUSAL);
});

test("after the hold's deadline the same service resumes the paused work", async () => {
  const s = await pausedOrphan();
  ownHold(s.ctx, Date.now() / 1000 - 1);
  await superviseTask(s.ctx, s.task.id, s.spawn);
  expect(s.spawned).toEqual([s.task.id]);
  expect(existsSync(join(s.ctx.pacerHome, "state", "work-pause.json"))).toBe(false);
});

// --- B2: a refused launch does not spend the budget ----------------------------------------------------------------

test("a refused launch keeps the resume intent and spends nothing", async () => {
  const s = await orphan();
  // A reservation an older desktop updater held, written as it left it.
  withDesktopCoordinator(s.ctx, db => {
    const state = ensureAdmission(db, true);
    db.query("UPDATE admission SET state = ? WHERE id = 1").run(JSON.stringify({ ...state, reservation: "b2-test" }));
  });
  for (const later of [0, 5, 10, 15]) {
    const t = await superviseTask({ ...s.ctx, now: s.ctx.now + later }, s.task.id, s.spawn);
    expect(t?.state).toBe("running");
  }
  expect(s.spawned).toEqual([]);
  expect(readTask(s.ctx, s.task.id)!.pausedForUpdate).toBeUndefined();
  await releaseReservation(s.ctx, "b2-test");
  await superviseTask({ ...s.ctx, now: s.ctx.now + 20 }, s.task.id, s.spawn);
  expect(s.spawned).toEqual([s.task.id]);
  expect(readTask(s.ctx, s.task.id)!.pausedForUpdate).toMatchObject({ resumes: 1, crash: true });
});

// --- S1 / S3: the agent process, by identity ----------------------------------------------------------------------

test("a child pid that now belongs to an unrelated process (reboot, pid reuse) does not block the resume", async () => {
  const s = await orphan();
  const child = join(s.dir, "child");
  writeFileSync(child, String(process.pid)); // alive, but started after the file below claims it was written
  const old = new Date(Date.now() - 86_400_000);
  utimesSync(child, old, old);
  expect((await superviseTask(s.ctx, s.task.id, s.spawn))?.state).toBe("running");
  expect(s.spawned).toEqual([s.task.id]);
});

test.skipIf(!canInspectProcesses)("an agent that outlived its wrapper is never resumed beside, by the sweep or by a runner", async () => {
  const s = await pausedOrphan();
  const agent = Bun.spawn(["sleep", "30"], { stdout: "ignore", stderr: "ignore" });
  try {
    await Bun.sleep(50);
    writeFileSync(join(s.dir, "child"), String(agent.pid)); // written after the agent started: this run's agent
    expect((await superviseTask(s.ctx, s.task.id, s.spawn))?.state).toBe("running");
    expect(s.spawned).toEqual([]);
    // A runner started by another path (generic relaunch, handover) starts no second agent either.
    const after = await runTask(s.ctx, s.task.id, s.deps);
    expect(after.state).toBe("running");
    expect(after.attempts).toHaveLength(0);
    expect(existsSync(join(s.log, "argv"))).toBe(false);
    expect(existsSync(`${runDir(s.ctx, s.task.id, 1)}-resume1`)).toBe(false);
  } finally { agent.kill("SIGKILL"); await agent.exited; }
  await superviseTask({ ...s.ctx, now: s.ctx.now + 1 }, s.task.id, s.spawn);
  expect(s.spawned).toEqual([s.task.id]);
}, 30_000);
