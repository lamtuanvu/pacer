// What a tool call of a canvas.projects plugin gets besides the project folder: the project's stored layout reports and the
// service's approval records, read only, in private copies that end with the call (P3-R28).
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readdirSync, readFileSync, realpathSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join } from "node:path";
import { expect, spyOn, test } from "bun:test";
import { callOp } from "../src/api/ops";
import { executor } from "./fixtures/plugin-tools";
import { privateFolder, resetPrivateFolderSweeps, SWEEP_EVERY_MS, sweepPrivateFolders } from "../src/canvas/private-copy";
import { reportKey, reportPath } from "../src/canvas/report";
import { recordApproval } from "../src/canvas/store";
import { shutdownPlugins } from "../src/plugins";
import { callPluginTool } from "../src/plugins/tool-call";
import { tmpDir } from "./helpers";
import { fakeCtx } from "./install-plugin-fixtures";
import { el, report, tokens } from "./fixtures/design/check-helpers";
import { serializeTokens } from "../plugins/pacer-design/system/tokens";

const HUMAN = { participant: "human" };
const HTML = "<!doctype html><title>Home</title><h1>Welcome back</h1>";
const sha = (t: string) => createHash("sha256").update(t).digest("hex");
const leftovers = () => readdirSync(realpathSync(tmpdir())).filter(n => n.startsWith("pacer-grant-"));

async function setup(status = "approved") {
  const top = realpathSync(tmpDir());
  const ctx = fakeCtx({ home: join(top, "home") });
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders: {claude-code: {}, codex: {}}\n");
  const folder = join(top, "repo", "design");
  mkdirSync(join(top, "repo", ".git"), { recursive: true });
  mkdirSync(join(folder, "boards"), { recursive: true });
  mkdirSync(join(folder, "system"), { recursive: true });
  writeFileSync(join(folder, "boards", "home.html"), HTML);
  writeFileSync(join(folder, "system", "tokens.json"), JSON.stringify(serializeTokens(tokens)));
  writeFileSync(join(folder, "canvas.json"), JSON.stringify({ v: 1, name: "Shop", kind: "design", boards: [{ id: "home", file: "boards/home.html", title: "Home", x: 0, y: 0, w: 1440, h: 900, status }] }));
  const id = ((await callOp(ctx, "canvas.project.open", { path: folder }, HUMAN)) as any).project.id as string;
  await callOp(ctx, "canvas.kind.enable", { kind: "design" }, HUMAN);
  return { ctx, id, folder };
}
function storeReport(ctx: any, id: string) {
  const now = reportKey(ctx, id, "home");
  const path = reportPath(ctx, id, "home", now.key, { w: 1440, h: 900 }, "light");
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, JSON.stringify(report([el({ selector: "#title", tag: "h1", text: "Welcome back" })], { board: "home", hash: now.board.hash })));
}

test("an agent that writes approved into canvas.json is refused: no person approved the board", async () => {
  const { ctx, id, folder } = await setup("approved");
  try {
    storeReport(ctx, id);
    const out = await callPluginTool(ctx, "pacer-design", "handoff", { project: id, boards: ["home"] }, { kind: "user" });
    expect(out.isError).toBe(true);
    expect(out.content[0]!.text).toContain("not_allowed");
    expect(existsSync(join(folder, "handoff"))).toBe(false);
    expect(leftovers()).toEqual([]);
  } finally { await shutdownPlugins(ctx); }
});

test("a board the person approved is handed off from the service's stored report, and the private copies are gone after", async () => {
  const { ctx, id, folder } = await setup("approved");
  try {
    storeReport(ctx, id);
    recordApproval(ctx, id, "home", sha(HTML));
    const out = await callPluginTool(ctx, "pacer-design", "handoff", { project: id }, { kind: "user" });
    expect(out.isError, out.content[0]!.text).toBe(false);
    expect(existsSync(join(folder, "handoff", "home.accept.json"))).toBe(true);
    expect(leftovers()).toEqual([]);
  } finally { await shutdownPlugins(ctx); }
});

test("an approval of other content (the board changed since) does not count, and a call without a stored report says no_renderer", async () => {
  const { ctx, id } = await setup("approved");
  try {
    recordApproval(ctx, id, "home", sha("something else"));
    storeReport(ctx, id);
    expect((await callPluginTool(ctx, "pacer-design", "handoff", { project: id }, { kind: "user" })).content[0]!.text).toContain("not_allowed");
    recordApproval(ctx, id, "home", sha(HTML));
    const folder = (await import("../src/canvas/store")).getProject(ctx, id)!.root;
    for (const f of readdirSync(join(ctx.pacerHome, "canvas", "reports", id, "home"))) (await import("node:fs")).rmSync(join(ctx.pacerHome, "canvas", "reports", id, "home", f));
    const out = await callPluginTool(ctx, "pacer-design", "handoff", { project: id }, { kind: "user" });
    expect(out.content[0]!.text).toContain("no_renderer");
    expect(existsSync(join(folder, "handoff"))).toBe(false);
    expect(leftovers()).toEqual([]);
  } finally { await shutdownPlugins(ctx); }
});

test("the host copies are private: a 0700 folder with 0600 files, removed by dispose", async () => {
  const { ctx, id } = await setup("approved");
  try {
    storeReport(ctx, id);
    recordApproval(ctx, id, "home", sha(HTML));
    const { hostGrant } = await import("../src/canvas/host-grant");
    const grant = await hostGrant(ctx, id, undefined);
    try {
      const dir = grant.dir!;
      expect(statSync(dir).mode & 0o777).toBe(0o700);
      const files = (function walk(d: string): string[] { return readdirSync(d, { withFileTypes: true }).flatMap(e => e.isDirectory() ? walk(join(d, e.name)) : [join(d, e.name)]); })(dir);
      expect(files.length).toBeGreaterThanOrEqual(2);
      for (const f of files) expect(statSync(f).mode & 0o777).toBe(0o600);
      expect(grant.resources!.trees!.map(t => t.name).sort()).toEqual(["approvals", "built", "reports"]);
    } finally { grant.dispose(); }
    expect(existsSync(grant.dir!)).toBe(false);
  } finally { await shutdownPlugins(ctx); }
});

const elements = [{ selector: "#title", tag: "h1", rect: { x: 0, y: 0, w: 200, h: 24 }, text: "Welcome back", color: "rgb(24, 24, 27)", background: "rgba(0, 0, 0, 0)", fontFamily: "system-ui", fontSize: 24, fontWeight: 600, lineHeight: 32, radius: [0, 0, 0, 0], padding: [0, 0, 0, 0], gap: null, overflowX: false, overflowY: false, clipped: false, role: null, name: null, focusable: false, href: null }];

test("only the reports of the board's current key are granted: another key (older system files, another view) is left out", async () => {
  const { ctx, id } = await setup("approved");
  try {
    storeReport(ctx, id);
    const now = reportKey(ctx, id, "home");
    const stale = reportPath(ctx, id, "home", "0".repeat(64), { w: 1440, h: 900 }, "light");
    writeFileSync(stale, JSON.stringify(report([el({ selector: "#old", text: "Welcome back" })], { board: "home", hash: now.board.hash })));
    recordApproval(ctx, id, "home", sha(HTML));
    const { hostGrant } = await import("../src/canvas/host-grant");
    const grant = await hostGrant(ctx, id, undefined);
    try {
      const names = readdirSync(join(grant.dir!, "reports"));
      expect(names).toHaveLength(1);
      expect(readFileSync(join(grant.dir!, "reports", names[0]!), "utf8")).not.toContain("#old");
    } finally { grant.dispose(); }
  } finally { await shutdownPlugins(ctx); }
});

test("a source that vanishes during the copy is skipped, not fatal", () => {
  const made = privateFolder("pacer-grant-", [{ name: "reports/0.json", from: "/nonexistent/x.json", optional: true }, { name: "reports/1.json", text: "{}" }], ["reports"]);
  try { expect(readdirSync(join(made.dir, "reports"))).toEqual(["1.json"]); } finally { made.dispose(); }
  expect(() => privateFolder("pacer-grant-", [{ name: "a.json", from: "/nonexistent/x.json" }])).toThrow();
  expect(leftovers()).toEqual([]);
});

test("C6: a private folder left by a process that was killed is removed; a live process's folder and other names stay", () => {
  const root = tmpDir();
  const dead = Bun.spawnSync(["true"]).pid;
  for (const name of [`pacer-grant-${dead}-aaaaaa`, `pacer-grant-${process.pid}-bbbbbb`, `pacer-grant-${process.ppid}-cccccc`, "pacer-grant-dddddd", `other-${dead}-x`])
    mkdirSync(join(root, name, "reports"), { recursive: true });
  sweepPrivateFolders(root, "pacer-grant-");
  expect(readdirSync(root).sort()).toEqual([`other-${dead}-x`, `pacer-grant-${process.pid}-bbbbbb`, `pacer-grant-${process.ppid}-cccccc`, "pacer-grant-dddddd"].sort());
  const made = privateFolder("pacer-grant-", []);
  try { expect(basename(made.dir).startsWith(`pacer-grant-${process.pid}-`)).toBe(true); } finally { made.dispose(); }
});

test("M4: a long-running process sweeps again after SWEEP_EVERY_MS, not only at its first folder", () => {
  const root = realpathSync(tmpdir()), prefix = "pacer-check-";
  privateFolder(prefix, []).dispose(); // this process has swept once now
  const dead = Bun.spawnSync(["true"]).pid, left = join(root, `${prefix}${dead}-zzzzzz`);
  mkdirSync(left);
  try {
    privateFolder(prefix, []).dispose();
    expect(existsSync(left)).toBe(true); // within the interval: not swept again
    const now = Date.now(), clock = spyOn(Date, "now").mockImplementation(() => now + SWEEP_EVERY_MS);
    try { privateFolder(prefix, []).dispose(); } finally { clock.mockRestore(); }
    expect(existsSync(left)).toBe(false);
  } finally {
    rmSync(left, { recursive: true, force: true });
    // R5: the sweep clock was moved ten minutes ahead; later tests in this process start from a clean one.
    resetPrivateFolderSweeps();
  }
});

test("the reports are capped in total size", async () => {
  const { ctx, id } = await setup("approved");
  try {
    const now = reportKey(ctx, id, "home");
    for (const [i, theme] of ["light", "dark"].entries()) {
      const path = reportPath(ctx, id, "home", now.key, { w: 1440 + i, h: 900 }, theme);
      mkdirSync(dirname(path), { recursive: true });
      writeFileSync(path, "x".repeat(1024));
    }
    recordApproval(ctx, id, "home", sha(HTML));
    const mod = await import("../src/canvas/host-grant");
    expect(mod.GRANT_REPORTS_MAX_BYTES).toBe(16 * 1024 * 1024);
    const grant = await mod.hostGrant(ctx, id, undefined);
    try { expect(readdirSync(join(grant.dir!, "reports"))).toHaveLength(2); } finally { grant.dispose(); }
  } finally { await shutdownPlugins(ctx); }
});

test("with no current report the call says no_renderer and names the command that renders it; after the check renders it, handoff works", async () => {
  const { ctx, id, folder } = await setup("approved");
  recordApproval(ctx, id, "home", sha(HTML));
  try {
    const none = await callPluginTool(ctx, "pacer-design", "handoff", { project: id }, { kind: "user" });
    expect(none.isError).toBe(true);
    expect(none.content[0]!.text).toContain("no_renderer");
    expect(none.content[0]!.text).toContain(`pacer canvas check ${id} --board home`);
    expect(none.content[0]!.text).toContain("canvas_check_run");
    // What the check's render leaves behind is a stored report at the board's current key.
    storeReport(ctx, id);
    const out = await callPluginTool(ctx, "pacer-design", "handoff", { project: id }, { kind: "user" });
    expect(out.isError, out.content[0]!.text).toBe(false);
    expect(existsSync(join(folder, "handoff", "home.accept.json"))).toBe(true);
    expect(leftovers()).toEqual([]);
  } finally { await shutdownPlugins(ctx); }
});

test("an executor reaches the reports and approvals of a project in its worktree and of no other", async () => {
  const { ctx } = await setup("approved");
  const top = realpathSync(tmpDir());
  const mine = executor(ctx, join(top, "repo")), other = executor(ctx, join(top, "repo"));
  const caller = { kind: "executor" as const, taskId: mine.id, workdir: mine.worktree };
  const make = async (root: string) => {
    mkdirSync(join(root, "boards"), { recursive: true });
    writeFileSync(join(root, "boards", "home.html"), HTML);
    writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: "W", kind: "design", boards: [{ id: "home", file: "boards/home.html", title: "Home", x: 0, y: 0, w: 1440, h: 900, status: "approved" }] }));
    return ((await callOp(ctx, "canvas.project.open", { path: root }, HUMAN)) as any).project.id as string;
  };
  const inside = await make(join(mine.worktree, "design")), theirs = await make(join(other.worktree, "design"));
  try {
    for (const project of [inside, theirs]) { storeReport(ctx, project); recordApproval(ctx, project, "home", sha(HTML)); }
    const before = leftovers();
    await expect(callPluginTool(ctx, "pacer-design", "handoff", { project: theirs }, caller)).rejects.toMatchObject({ code: "capability_denied" });
    expect(leftovers()).toEqual(before);
    const ok = await callPluginTool(ctx, "pacer-design", "handoff", { project: inside }, caller);
    expect(ok.isError, ok.content[0]!.text).toBe(false);
    expect(existsSync(join(mine.worktree, "design", "handoff", "home.accept.json"))).toBe(true);
    expect(leftovers()).toEqual(before);
  } finally { await shutdownPlugins(ctx); }
});
