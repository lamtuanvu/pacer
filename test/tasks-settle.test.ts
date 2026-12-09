import { expect, test } from "bun:test";
import { existsSync, mkdirSync, utimesSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { gitInfo } from "../src/core/git";
import { createTaskWorktree } from "../src/supervisor/worktree";
import { createTask, readTask, updateTask } from "../src/tasks/store";
import { autoSettleTask, findBuildOutput, pruneRunLogs, releaseBuildOutput, settleTask } from "../src/tasks/settle";
import * as tasks from "../src/core/tasks";
import type { TaskState } from "../src/tasks/types";
import { fakeCtx, gitRepo, realRun } from "./helpers";


const git = (cwd: string, ...args: string[]) => {
  const r = Bun.spawnSync(["git", "-C", cwd, "-c", "user.name=t", "-c", "user.email=t@t", ...args]);
  if (r.exitCode !== 0) throw new Error(`git ${args.join(" ")}: ${r.stderr}`);
};

/** A repo whose main branch ignores target/ and node_modules/, with a task worktree full of build output. */
async function settled(o: { state?: TaskState; dirty?: boolean; openForMessages?: boolean } = {}) {
  const ctx = fakeCtx({ run: realRun }), repo = gitRepo();
  writeFileSync(join(repo, ".gitignore"), "target/\nnode_modules/\n");
  git(repo, "add", ".gitignore"); git(repo, "commit", "-qm", "ignore");
  const t = createTask(ctx, { brief: { goal: "g", repo }, kind: null, requestedExecutor: null, timeoutS: 60 });
  const info = await gitInfo(realRun, repo); if ("error" in info) throw new Error(info.error);
  const w = await createTaskWorktree(ctx, info, t.id, "main"); if ("error" in w) throw new Error(w.error);
  for (const dir of ["target/debug/deps", "crates/x/target/debug", "app/node_modules/pkg", "node_modules/pkg"]) mkdirSync(join(w.path, dir), { recursive: true });
  writeFileSync(join(w.path, "target/CACHEDIR.TAG"), "Signature: 8a477f597d28d172789f06886806bc55\n");
  writeFileSync(join(w.path, "crates/x/target/.rustc_info.json"), "{}");
  writeFileSync(join(w.path, "target/debug/deps/libbig.rlib"), "x".repeat(1024));
  writeFileSync(join(w.path, "node_modules/pkg/index.js"), "");
  writeFileSync(join(w.path, "change.txt"), "work\n");
  git(w.path, "add", "change.txt"); git(w.path, "commit", "-qm", "work");
  if (o.dirty) writeFileSync(join(w.path, "wip.txt"), "uncommitted");
  const rd = join(ctx.pacerHome, "runs", t.id, "1"); mkdirSync(rd, { recursive: true });
  updateTask(ctx, t.id, x => {
    // Closed for messages, so no follow-up turn holds the worktree (see the messages test below).
    if (!o.openForMessages) x.msgClosed = true;
    x.state = o.state ?? "failed"; x.worktree = w.workdir; x.baseBranch = "main"; x.baseSha = Bun.spawnSync(["git", "-C", repo, "rev-parse", "main"]).stdout.toString().trim();
    x.run = { dir: rd, attempt: 1, executor: "codex", startedAt: 1, mode: "new", workdir: w.workdir, logFile: "" };
  });
  return { ctx, t, w, repo };
}

test("findBuildOutput finds cargo targets and node_modules but not unmarked target folders", async () => {
  const { w } = await settled();
  mkdirSync(join(w.path, "docs/target"), { recursive: true });
  expect(findBuildOutput(w.path).map(p => p.slice(w.path.length + 1)).sort())
    .toEqual(["app/node_modules", "crates/x/target", "node_modules", "target"]);
});

test("a failed, unreviewed task loses its build output and its clean worktree; the branch keeps its commits", async () => {
  const { ctx, t, w, repo } = await settled();
  const before = await tasks.diff(ctx, t.id);
  expect(before.patch).toContain("+work");
  const r = await settleTask(ctx, t.id);
  expect(r?.buildOutput.sort()).toEqual(["app/node_modules", "crates/x/target", "node_modules", "target"]);
  expect(r?.worktreeRemoved).toBe(true);
  expect(existsSync(w.path)).toBe(false);
  expect(Bun.spawnSync(["git", "-C", repo, "rev-parse", "--verify", `pacer/${t.id}`]).exitCode).toBe(0);
  // The review diff was saved before the checkout went.
  expect((await tasks.diff(ctx, t.id)).patch).toContain("+work");
});

test("a task whose last attempt hit a limit has no run record; its recorded worktree is still settled", async () => {
  const { ctx, t, w } = await settled({ state: "limit" });
  updateTask(ctx, t.id, x => { delete x.run; });
  const r = await settleTask(ctx, t.id);
  expect(r?.worktreeRemoved).toBe(true);
  expect(existsSync(w.path)).toBe(false);
});

test("a remote task's recorded worktree is the host's to clean", async () => {
  const { ctx, t, w } = await settled();
  updateTask(ctx, t.id, x => { delete x.run; x.result = { status: "failed", executor: "codex@devbox", model: null, files: "", report: "", backend: "direct", worktree: `devbox:${w.path}` }; });
  expect(await settleTask(ctx, t.id)).toBeNull();
  expect(existsSync(join(w.path, "target"))).toBe(true);
});

test("a dirty worktree keeps its uncommitted files but still loses its build output", async () => {
  const { ctx, t, w } = await settled({ dirty: true });
  const r = await settleTask(ctx, t.id);
  expect(r).toEqual({ buildOutput: expect.any(Array), worktreeRemoved: false, kept: "uncommitted changes" });
  expect(existsSync(join(w.path, "wip.txt"))).toBe(true);
  expect(existsSync(join(w.path, "target"))).toBe(false);
  expect(existsSync(join(w.path, "node_modules"))).toBe(false);
});

test("a task still open for message turns keeps its worktree but loses its build output", async () => {
  const { ctx, t, w } = await settled({ openForMessages: true });
  const r = await settleTask(ctx, t.id);
  expect(r?.worktreeRemoved).toBe(false);
  expect(r?.kept).toContain("open for messages");
  expect(existsSync(join(w.path, "change.txt"))).toBe(true);
  expect(existsSync(join(w.path, "target"))).toBe(false);
});

test("tracked or unignored build folders are never deleted", async () => {
  const { ctx, t, w } = await settled({ dirty: true });
  // A tracked file inside node_modules and a target folder git does not ignore.
  writeFileSync(join(w.path, ".gitignore"), "node_modules/\n");
  mkdirSync(join(w.path, "vendor/node_modules/kept"), { recursive: true });
  writeFileSync(join(w.path, "vendor/node_modules/kept/a.js"), "");
  git(w.path, "add", "-f", "vendor/node_modules/kept/a.js");
  const r = await releaseBuildOutput(ctx, w.path);
  expect(r.removed.sort()).toEqual(["app/node_modules", "node_modules"]);
  expect(existsSync(join(w.path, "target"))).toBe(true);
  expect(existsSync(join(w.path, "vendor/node_modules/kept/a.js"))).toBe(true);
  void t;
});

test("running and waiting tasks are left alone", async () => {
  for (const state of ["running", "needs_input", "queued"] as const) {
    const { ctx, t, w } = await settled({ state });
    expect(await settleTask(ctx, t.id)).toBeNull();
    expect(existsSync(join(w.path, "target"))).toBe(true);
  }
});

test("a checkout reused by an active retry is kept until the retry settles", async () => {
  const { ctx, t, w } = await settled();
  const retry = createTask(ctx, { brief: { goal: "g", repo: w.path }, kind: null, requestedExecutor: null, timeoutS: 60 });
  updateTask(ctx, retry.id, x => { x.state = "running"; x.retryOf = t.id; x.worktree = w.workdir; x.msgClosed = true; });
  updateTask(ctx, t.id, x => { x.retriedBy = retry.id; });
  expect(await settleTask(ctx, t.id)).toBeNull();
  expect(existsSync(join(w.path, "target"))).toBe(true);
  updateTask(ctx, retry.id, x => { x.state = "done"; });
  await autoSettleTask(ctx, retry.id);
  expect(existsSync(w.path)).toBe(false);
});

test("execution.auto_clean: false turns settle cleanup off", async () => {
  const { ctx, t, w } = await settled();
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders: {claude-code: {}, codex: {}}\npacing: {policy: priority}\nrouting: [{default: [codex]}]\nexecution: {auto_clean: false}\n");
  await autoSettleTask(ctx, t.id);
  expect(existsSync(join(w.path, "target"))).toBe(true);
});

test("pruneRunLogs keeps recent and active tasks' logs, prunes by age and by count, and keeps diff.json", () => {
  const ctx = fakeCtx();
  const make = (state: TaskState, endedAt: number) => {
    const t = createTask(ctx, { brief: { goal: "g", repo: "." }, kind: null, requestedExecutor: null, timeoutS: 60 });
    const dir = join(ctx.pacerHome, "runs", t.id, "1");
    mkdirSync(dir, { recursive: true });
    for (const name of ["stdout", "session.log", "diff.json"]) writeFileSync(join(dir, name), "x");
    updateTask(ctx, t.id, x => {
      x.state = state; x.createdAt = 1;
      x.attempts = [{ executor: "codex", model: null, startedAt: 1, endedAt, outcome: state === "running" ? "running" : "failed" } as never];
    });
    // updateTask stamps settledAt when the state first settles; record when this one did.
    if (state !== "running") updateTask(ctx, t.id, x => { x.settledAt = endedAt; });
    return t.id;
  };
  const day = 86_400;
  const old = make("failed", ctx.now - 10 * day), recent = [1, 2, 3].map(i => make("done", ctx.now - i * 60));
  const running = make("running", ctx.now - 30 * day);
  // Folders that are not a task's stay.
  mkdirSync(join(ctx.pacerHome, "runs", "assistant", "turn"), { recursive: true });
  const has = (id: string, name: string) => existsSync(join(ctx.pacerHome, "runs", id, "1", name));
  // Newest first: recent[0] and recent[1] fit the count; recent[2] is over it and `old` is over the age.
  expect(pruneRunLogs(ctx, { days: 7, max: 2 }).sort()).toEqual([old, recent[2]!].sort());
  expect(has(old, "stdout")).toBe(false);
  expect(has(old, "diff.json")).toBe(true);
  expect(has(recent[0]!, "stdout") && has(recent[1]!, "stdout")).toBe(true);
  expect(has(running, "stdout")).toBe(true);
  expect(existsSync(join(ctx.pacerHome, "runs", "assistant", "turn"))).toBe(true);
  // Already pruned folders are not reported again; 0 turns both limits off.
  expect(pruneRunLogs(ctx, { days: 7, max: 2 })).toEqual([]);
  expect(pruneRunLogs(ctx, { days: 0, max: 0 })).toEqual([]);
  expect(readTask(ctx, old)?.state).toBe("failed");
  void utimesSync;
});
