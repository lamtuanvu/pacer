// The real pacer-design plugin as a process under canvas.check: the findings that gate `ready` come from files the host
// granted through trees (project, linked source, reports), not from a blanket read grant (ruling P3-R26).
import { afterEach, expect, test } from "bun:test";
import { mkdirSync, readdirSync, realpathSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { callOp } from "../src/api/ops";
import { blocking, checkViewport, listFindings, runChecks } from "../src/canvas/check";
import { reportKey, reportPath } from "../src/canvas/report";
import type { ProjectState } from "../src/canvas/scan";
import { shutdownPlugins } from "../src/plugins";
import type { Ctx } from "../src/types";
import { starterFiles } from "../plugins/pacer-design/system/rules";
import { sourceHash, memoryFiles } from "../plugins/pacer-design/system/source";
import { el, report } from "./fixtures/design/check-helpers";
import { tmpDir } from "./helpers";
import { fakeCtx } from "./install-plugin-fixtures";

const HUMAN = { participant: "human" };
const homes: Ctx[] = [];
afterEach(async () => { for (const c of homes.splice(0)) await shutdownPlugins(c); });

async function world(files: Record<string, string>, index: Record<string, unknown> = {}) {
  const ctx = fakeCtx({});
  homes.push(ctx);
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders: {claude-code: {}, codex: {}}\n");
  await callOp(ctx, "canvas.kind.enable", { kind: "design" }, HUMAN);
  const repo = join(realpathSync(tmpDir()), "repo");
  const root = join(repo, "design");
  mkdirSync(join(repo, ".git"), { recursive: true });
  const system = Object.fromEntries(Object.entries(starterFiles()).map(([p, t]) => [`system/${p}`, t]));
  const all: Record<string, string> = {
    "canvas.json": JSON.stringify({ v: 1, name: "P", kind: "design", boards: [{ id: "home", file: "home.html", title: "home", x: 0, y: 0, w: 400, h: 300, status: "draft" }], ...index }),
    ...system, ...files,
  };
  for (const [p, t] of Object.entries(all)) { mkdirSync(dirname(join(root, p)), { recursive: true }); writeFileSync(join(root, p), t); }
  const state = await callOp(ctx, "canvas.project.open", { path: root }, HUMAN) as ProjectState;
  return { ctx, repo, root, id: state.project.id };
}

/** What a page that rendered the board would have uploaded. */
function render(ctx: Ctx, id: string, elements: ReturnType<typeof el>[]): void {
  const now = reportKey(ctx, id, "home"), size = checkViewport(now.board);
  for (const theme of ["light", "dark"] as const) {
    const path = reportPath(ctx, id, "home", now.key, size, theme);
    mkdirSync(dirname(path), { recursive: true });
    writeFileSync(path, JSON.stringify({ ...report(elements, { theme, hash: now.board.hash, viewport: size, board: "home" }) }));
  }
}
const mine = (ctx: Ctx, id: string) => listFindings(ctx, id, { board: "home" }).filter(f => f.plugin === "pacer-design");

test("canvas.check finds a broken board link, a missing asset and a stale source, so the board is refused ready", async () => {
  const html = '<!doctype html><html><head><title>h</title><link rel="stylesheet" href="system/tokens.css"></head><body><a href="gone.html">x</a><img src="img/hero.png" alt="x"><img src="system/nope.png" alt="y"></body></html>';
  const { ctx, repo, id } = await world({ "home.html": html }, { system: { source: "ds", sourceHash: "old" } });
  mkdirSync(join(repo, "ds"), { recursive: true });
  writeFileSync(join(repo, "ds", "tokens.json"), JSON.stringify({ color: { tokens: [] } }));
  render(ctx, id, [el({ tag: "body", selector: "html > body", rect: { x: 0, y: 0, w: 400, h: 300 } })]);
  const leftovers = () => readdirSync(realpathSync(tmpdir())).filter(n => n.startsWith("pacer-check-"));
  const before = leftovers().length;
  await runChecks(ctx, id, "home");
  // The copies of the reports go with the call.
  expect(leftovers().length).toBe(before);
  const rules = mine(ctx, id).map(f => `${f.rule}:${f.severity}`);
  expect(rules).toEqual(expect.arrayContaining(["link.board:block", "asset.missing:block", "system.stale:warn"]));
  expect(rules).not.toContain("check.failed:info");
  expect(mine(ctx, id).filter(f => f.rule === "asset.missing")).toHaveLength(2);
  expect(rules).not.toContain("render.unverified:block");
  expect(blocking(ctx, id, "home").map(f => f.rule)).toEqual(expect.arrayContaining(["link.board", "asset.missing"]));
  const rev = ((await callOp(ctx, "canvas.project.get", { id })) as ProjectState).project.rev;
  const refused = await callOp(ctx, "canvas.board.set", { id, board: "home", expect_rev: rev, status: "ready" }, { inService: true }).catch(e => e);
  expect(refused).toMatchObject({ code: "conflict" });
});

test("canvas.check judges system.stale from the linked source's tree and a board that is fine passes its rules", async () => {
  const tokens = JSON.stringify({ color: { tokens: [{ name: "ink", value: "#111111" }] } });
  const { ctx, repo, id } = await world({ "home.html": '<!doctype html><html><head><title>h</title></head><body><p>hi</p></body></html>' }, { system: { source: "ds", sourceHash: await sourceHash(memoryFiles({ "tokens.json": tokens })) } });
  mkdirSync(join(repo, "ds"), { recursive: true });
  writeFileSync(join(repo, "ds", "tokens.json"), tokens);
  render(ctx, id, []);
  await runChecks(ctx, id, "home");
  const found = mine(ctx, id);
  expect(found.map(f => f.rule)).not.toContain("check.failed");
  expect(found.map(f => f.rule)).not.toContain("link.board");
  expect(found.map(f => f.rule)).not.toContain("asset.missing");
  // The recorded hash equals the source's now.
  expect(found.find(f => f.rule === "system.stale")).toBeUndefined();
});
