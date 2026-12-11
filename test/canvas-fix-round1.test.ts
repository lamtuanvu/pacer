/** Fix round 1: findings listed once, overrides marked, and the check kinds a project answers to. */
import { afterAll, beforeAll, expect, test } from "bun:test";
import { mkdirSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { callOp } from "../src/api/ops";
import { eventsSince } from "../src/api/events";
import type { Finding } from "../src/canvas/findings";
import type { ProjectState } from "../src/canvas/scan";
import { canvasCmd } from "../src/commands/canvas";
import { shutdownPlugins } from "../src/plugins";
import { startServer } from "../src/serve/http";
import type { Ctx } from "../src/types";
import { tmpDir } from "./helpers";
import { checkHome, enableChecker, installChecker } from "./fixtures/canvas-check-plugins";

let ctx: Ctx, server: ReturnType<typeof startServer>, id: string, plainId: string;
const entry = (b: string) => ({ id: b, file: `${b}.html`, title: b, x: 0, y: 0, w: 400, h: 300, status: "draft" });
const human = { participant: "human" } as const;

async function project(name: string, kind: string | undefined, boards: Record<string, string>): Promise<string> {
  const root = join(realpathSync(tmpDir()), "design", name);
  mkdirSync(root, { recursive: true });
  writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name, ...(kind ? { kind } : {}), boards: Object.keys(boards).map(entry) }));
  for (const [b, text] of Object.entries(boards)) writeFileSync(join(root, `${b}.html`), text);
  return ((await callOp(ctx, "canvas.project.open", { path: root }, human)) as ProjectState).project.id;
}

beforeAll(async () => {
  ctx = checkHome();
  installChecker(ctx, "fx-check-a");
  await enableChecker(ctx, "fx-check-a");
  id = await project("app", "fx-kind", { dup: "DUP", fail: "FAIL" });
  plainId = await project("plain", undefined, { a: "ok" });
  server = startServer(() => ({ ...ctx, now: Date.now() / 1000 }), { port: 0, pumpMs: 0 });
  ctx.env.PACER_PORT = String(server.port);
});
afterAll(async () => { server.stop(); await shutdownPlugins(ctx); });

const list = async (board: string) => ((await callOp(ctx, "canvas.finding.list", { id, board }, human)) as { findings: Finding[] }).findings;

test("a finding a plugin reports twice is listed once", async () => {
  await canvasCmd(["board", "set", id, "dup", "--status", "ready"], ctx, { isTTY: true } as never);
  const found = (await list("dup")).filter(f => f.rule.endsWith(".dup"));
  expect(found).toHaveLength(1);
});

test("after the person overrides, blocking findings are marked overridden in the service and in the CLI", async () => {
  const blocked = await canvasCmd(["board", "set", id, "fail", "--status", "ready"], ctx, { isTTY: true } as never);
  expect(blocked.code).not.toBe(0);
  expect((await list("fail")).every(f => f.overridden !== true)).toBe(true);
  expect((await canvasCmd(["findings", id, "--board", "fail"], ctx, { isTTY: true } as never)).out).not.toMatch(/overridden/);
  const ready = await canvasCmd(["board", "set", id, "fail", "--status", "ready", "--override-findings"], ctx, { isTTY: true } as never);
  expect(ready.code).toBe(0);
  const after = await list("fail");
  expect(after.filter(f => f.severity === "block").every(f => f.overridden === true)).toBe(true);
  expect((await canvasCmd(["findings", id, "--board", "fail"], ctx, { isTTY: true } as never)).out).toMatch(/overridden/);
  expect((await canvasCmd(["findings", id, "--board", "fail", "--json"], ctx, { isTTY: true } as never)).out).toMatch(/"overridden": ?true/);
});

test("canvas.project.get names the check kinds the project answers to", async () => {
  const withKind = await callOp(ctx, "canvas.project.get", { id }, human) as ProjectState & { check_kinds: string[] };
  expect(withKind.check_kinds).toEqual(["fx-kind"]);
  const without = await callOp(ctx, "canvas.project.get", { id: plainId }, human) as ProjectState & { check_kinds: string[] };
  expect(without.check_kinds).toEqual([]);
});

test("a project whose canvas.json names a served kind only in its design run's copy answers to that kind; any other task's view does not add one (N1)", async () => {
  const { saveViewIndex, upsertView } = await import("../src/canvas/store");
  const viewOnly = await project("view-only", undefined, { a: "ok" });
  // Another task's view, of no design run of this project, names a kind: an agent's word, never remembered.
  upsertView(ctx, { projectId: viewOnly, view: "task:tsk_viewkind", root: tmpDir(), taskId: "tsk_viewkind", state: "ok" });
  saveViewIndex(ctx, viewOnly, "task:tsk_viewkind", { v: 1, name: "view-only", kind: "fx-kind", boards: [] } as never);
  {
    const { projectKinds } = await import("../src/canvas/check");
    const { getProject } = await import("../src/canvas/store");
    expect(projectKinds(ctx, getProject(ctx, viewOnly)!)).toEqual([]);
  }
  // The design run's own copy names it.
  upsertView(ctx, { projectId: viewOnly, view: "checkout:run-run_abcdefghij", root: tmpDir(), taskId: null, state: "ok" });
  saveViewIndex(ctx, viewOnly, "checkout:run-run_abcdefghij", { v: 1, name: "view-only", kind: "fx-kind", boards: [] } as never);
  // The kind is read from the views the project has (a project read rescans them first; this one stands for a live task's view).
  const { projectKinds } = await import("../src/canvas/check");
  const { getProject } = await import("../src/canvas/store");
  expect(projectKinds(ctx, getProject(ctx, viewOnly)!)).toEqual(["fx-kind"]);
  // Remembered from then on, as a kind its base names is.
  const got = await callOp(ctx, "canvas.project.get", { id: viewOnly }, human) as ProjectState & { check_kinds: string[] };
  expect(got.check_kinds).toEqual(["fx-kind"]);
});

test("pacer plugin enable of a plugin a canvas kind turns on prints the refusal and its hint", async () => {
  const { pluginsCmd } = await import("../src/commands/plugins");
  const r = await pluginsCmd(["enable", "pacer-design"], ctx);
  expect(r.code).not.toBe(0);
  expect(r.err).toMatch(/canvas kind/);
  expect(r.err).toContain("Run pacer canvas kinds, then pacer canvas enable <kind> in your own terminal.");
});

test("an override is announced: the board's finding event carries overridden", async () => {
  const board = "fail2";
  const root = join(realpathSync(tmpDir()), "design", "ev");
  mkdirSync(root, { recursive: true });
  writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: "ev", kind: "fx-kind", boards: [entry(board)] }));
  writeFileSync(join(root, `${board}.html`), "FAIL");
  const pid = ((await callOp(ctx, "canvas.project.open", { path: root }, human)) as ProjectState).project.id;
  await canvasCmd(["board", "set", pid, board, "--status", "ready"], ctx, { isTTY: true } as never);
  const mine = () => eventsSince(ctx, 0, 3).events.filter(e => e.type === "canvas_finding" && (e.data as { projectId?: string; board?: string }).projectId === pid && (e.data as { board?: string }).board === board);
  const before = mine().length;
  expect(before).toBeGreaterThan(0);
  expect(JSON.stringify(mine().at(-1)!.data)).not.toContain("overridden");
  await canvasCmd(["board", "set", pid, board, "--status", "ready", "--override-findings"], ctx, { isTTY: true } as never);
  const last = mine();
  expect(last.length).toBeGreaterThan(before);
  const value = last.at(-1)!.data as { findings: Finding[] };
  expect(value.findings.filter(f => f.severity === "block").every(f => f.overridden === true)).toBe(true);
});
