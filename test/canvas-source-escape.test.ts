// A design system source the agent wrote into canvas.json never reaches outside the repository: not for a check plugin's
// read tree, not for a tool grant, not in the consent preview (security review I1).
import { expect, test } from "bun:test";
import { mkdirSync, realpathSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { callOp } from "../src/api/ops";
import { callResources } from "../src/canvas/check";
import { previewKind } from "../src/canvas/kinds";
import { canvasTreeRequests, linkedSourcePath } from "../src/plugins/canvas-grant";
import type { PluginManifest } from "../src/plugins/protocol";
import type { Ctx } from "../src/types";
import { fakeCtx } from "./install-plugin-fixtures";
import { tmpDir } from "./helpers";

const HUMAN = { participant: "human" };
async function open(ctx: Ctx, folder: string, source: string): Promise<string> {
  mkdirSync(folder, { recursive: true });
  writeFileSync(join(folder, "canvas.json"), JSON.stringify({ v: 1, name: "P", boards: [], system: { source } }));
  return ((await callOp(ctx, "canvas.project.open", { path: folder }, HUMAN)) as any).project.id;
}
function world() {
  const top = realpathSync(tmpDir());
  const ctx = fakeCtx({ home: join(top, "home") });
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders: {claude-code: {}, codex: {}}\n");
  const repo = join(top, "repo");
  mkdirSync(join(repo, ".git"), { recursive: true });
  mkdirSync(join(repo, "ds"), { recursive: true });
  mkdirSync(join(top, "outside", "secret"), { recursive: true });
  symlinkSync(join(top, "outside"), join(repo, "out-link"));
  return { top, ctx, repo };
}
const manifest = { capabilities: [{ name: "fs.tree" }, { name: "canvas.projects" }] } as unknown as PluginManifest;
const params = (projectPath: string) => ({ project: { id: "x", name: "P" }, board: { id: "b", file: "b.html" }, hash: "h", boardPath: join(projectPath, "b.html"), projectPath, assetsPath: null, reports: [] }) as any;

const ESCAPES = ["design/../../outside/secret", "../outside/secret", "ds/../../outside/secret", "out-link/secret", "x/../../../outside"];

test("no escaping source is granted through the check path, a tool grant or the preview", async () => {
  const { top, ctx, repo } = world();
  const absolute = join(top, "outside", "secret");
  for (const [i, source] of [...ESCAPES, absolute].entries()) {
    const folder = join(repo, `p${i}`);
    const id = await open(ctx, folder, source);
    const project = { root: folder, repo };
    expect(linkedSourcePath(project), source).toBeNull();
    const granted = callResources(ctx, manifest, params(folder), repo);
    try { expect((granted.resources.trees ?? []).map(t => t.name), source).toEqual(["project"]); } finally { granted.dispose(); }
    expect(canvasTreeRequests(ctx, { kind: "planner" }, undefined, id).map(r => r.name), source).toEqual([`project-${id.replace("_", "-")}`]);
    // A named source (`from`) is refused as well.
    expect(() => canvasTreeRequests(ctx, { kind: "planner" }, undefined, id, [], source), source).toThrow();
    for (const p of previewKind(ctx, "design").will.folders.linkedSources) expect(p.startsWith(repo)).toBe(true);
  }
});

test("a source inside the repository is granted, normalised, and the preview shows the normalised path", async () => {
  const { ctx, repo } = world();
  const folder = join(repo, "design");
  await open(ctx, folder, "a/../ds");
  expect(linkedSourcePath({ root: folder, repo })).toBe(join(repo, "ds"));
  const granted = callResources(ctx, manifest, params(folder), repo);
  try { expect((granted.resources.trees ?? []).map(t => [t.name, t.path])).toEqual([["project", folder], ["source", join(repo, "ds")]]); } finally { granted.dispose(); }
  expect(previewKind(ctx, "design").will.folders.linkedSources).toEqual([join(repo, "ds")]);
});

test("a case variant of a folder never names anything but that folder", async () => {
  const { ctx, repo } = world();
  const folder = join(repo, "design");
  await open(ctx, folder, "DS");
  const granted = linkedSourcePath({ root: folder, repo });
  // On a case-insensitive disk it is the real `ds`; on a case-sensitive one there is none. Either way it stays inside.
  expect(granted === null || granted === join(repo, "ds")).toBe(true);
});
