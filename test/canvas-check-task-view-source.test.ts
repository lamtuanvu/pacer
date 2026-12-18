// A task view's check reads the design system source from that task's worktree, not from the main checkout (review M4).
import { expect, test } from "bun:test";
import { mkdirSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { callResources, repoOfView } from "../src/canvas/check";
import { scanProject } from "../src/canvas/scan";
import { openProject } from "../src/canvas/store";
import type { PluginManifest } from "../src/plugins/protocol";
import { createTask, updateTask } from "../src/tasks/store";
import { fakeCtx, tmpDir } from "./helpers";

const git = (cwd: string, ...args: string[]) => {
  const r = Bun.spawnSync(["git", "-c", "user.email=t@t", "-c", "user.name=t", "-c", "commit.gpgsign=false", ...args], { cwd });
  if (r.exitCode !== 0) throw new Error(`git ${args.join(" ")}: ${r.stderr.toString()}`);
};
const REL = "design/app";
const manifest = { capabilities: [{ name: "fs.tree" }, { name: "canvas.projects" }] } as unknown as PluginManifest;

test("the task view's check grants the source of the task's worktree; the base view's the main checkout's", () => {
  const ctx = fakeCtx();
  const base = realpathSync(tmpDir());
  const repo = join(base, "repo"), project = join(repo, REL);
  mkdirSync(join(project), { recursive: true });
  mkdirSync(join(repo, "ds"));
  writeFileSync(join(repo, "ds", "main-only.txt"), "main");
  writeFileSync(join(project, "canvas.json"), JSON.stringify({ v: 1, name: "App", boards: [], system: { source: "ds" } }));
  git(repo, "init", "-q", "-b", "main");
  git(repo, "add", ".");
  git(repo, "commit", "-q", "-m", "init");
  const wt = join(base, "wt");
  git(repo, "worktree", "add", "-q", "-b", "task", wt);
  // The task changed the source: only its worktree has this file.
  writeFileSync(join(wt, "ds", "task-only.txt"), "task");
  const created = createTask(ctx, { brief: { goal: "design", repo }, kind: null, requestedExecutor: null, timeoutS: 600 });
  const task = updateTask(ctx, created.id, t => { t.state = "running"; t.executor = "codex"; t.worktree = wt; });
  const row = openProject(ctx, { root: project, repo, relPath: REL, name: "App" });
  scanProject(ctx, row.id);

  expect(repoOfView(ctx, row, "base")).toBe(repo);
  expect(repoOfView(ctx, row, `task:${task.id}`)).toBe(wt);

  const params = (root: string) => ({ project: { id: row.id, name: "App" }, board: { id: "a", file: "a.html" }, hash: "h", boardPath: join(root, "a.html"), projectPath: root, assetsPath: null, reports: [] }) as any;
  const sourceOf = (viewRepo: string | null, root: string) => {
    const granted = callResources(ctx, manifest, params(root), viewRepo);
    try { return (granted.resources.trees ?? []).find(t => t.name === "source")?.path; } finally { granted.dispose(); }
  };
  expect(sourceOf(repoOfView(ctx, row, `task:${task.id}`), join(wt, REL))).toBe(join(wt, "ds"));
  expect(sourceOf(repoOfView(ctx, row, "base"), project)).toBe(join(repo, "ds"));
});
