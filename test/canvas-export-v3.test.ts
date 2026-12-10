// Claude Design exports (canvas.json version 3): read as boards, opened read-only or imported as an editable copy.
import { expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { cpSync, existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { basename, dirname, join, relative } from "node:path";
import { callOp } from "../src/api/ops";
import { parseIndex } from "../src/canvas/schema";
import { boardIdFromFile } from "../src/canvas/export-v3";
import { writeProjectIndex, type ProjectState } from "../src/canvas/scan";
import { canvasTreeRequests, projectTreeName } from "../src/plugins/canvas-grant";
import { canvasPreviewRoute } from "../src/serve/canvas-preview-routes";
import { canvasCmd } from "../src/commands/canvas";
import { createTask, updateTask } from "../src/tasks/store";
import type { Ctx } from "../src/types";
import { fakeCtx, tmpDir } from "./helpers";

const FIXTURE = join(import.meta.dir, "fixtures", "canvas-export-v3");
const REAL_EXPORT = join(import.meta.dir, "..", "docs", "design", "project");
const HUMAN = { participant: "human" };
type Opened = ProjectState & { read_only?: true; export?: { format: string; version: number; title: string }; imported_from?: string; skipped?: string[] };

/** A copy of the fixture export in a temp folder: `<tmp>/designs/shell`. */
function exportCopy(): string {
  const root = join(realpathSync(tmpDir()), "designs", "shell");
  mkdirSync(dirname(root), { recursive: true });
  cpSync(FIXTURE, root, { recursive: true });
  return root;
}

/** Every file below `root`, relative, with its sha256: what "byte for byte unchanged" is checked against. */
function hashes(root: string): Record<string, string> {
  const out: Record<string, string> = {};
  const walk = (dir: string) => {
    for (const e of readdirSync(dir, { withFileTypes: true })) {
      const abs = join(dir, e.name);
      if (e.isDirectory()) walk(abs);
      else if (e.isSymbolicLink()) out[relative(root, abs)] = `link`;
      else out[relative(root, abs)] = createHash("sha256").update(readFileSync(abs)).digest("hex");
    }
  };
  walk(root);
  return out;
}

async function rejects(p: Promise<unknown>, code: string): Promise<any> {
  let err: unknown;
  try { await p; } catch (e) { err = e; }
  expect(err).toBeDefined();
  expect((err as { code?: string }).code).toBe(code);
  return err;
}

const cliCtx = (): Ctx => { const ctx = fakeCtx(); ctx.env.PACER_API = "inprocess"; return ctx; };

// ---- reader ----

test("a v3 index reads as the v1 shape: title, boards in order, ids from file names, draft, geometry kept, marked as an export", () => {
  const parsed = parseIndex(readFileSync(join(FIXTURE, "canvas.json"), "utf8"));
  expect(parsed.ok).toBe(true);
  if (!parsed.ok) return;
  expect(parsed.index).toEqual({
    v: 1, name: "Shell Parts", assets: "ds", format: "claude-design",
    boards: [
      { id: "top-bar", file: "TopBar.dc.html", title: "Title bar", x: 0, y: 0, w: 1440, h: 36, status: "draft" },
      { id: "status-bar", file: "StatusBar.dc.html", title: "Status bar", x: 0, y: 164, w: 1440, h: 40, status: "draft" },
    ],
  });
});

test("board ids: camelCase to kebab, other characters to hyphens, repeats numbered, boards not in order come last", () => {
  expect(boardIdFromFile("TopBar.dc.html")).toBe("top-bar");
  expect(boardIdFromFile("HTMLView.dc.html")).toBe("html-view");
  expect(boardIdFromFile("Settings 2 (old).html")).toBe("settings-2-old");
  expect(boardIdFromFile("sub/NewTask.dc.html")).toBe("sub-new-task");
  expect(boardIdFromFile("!!!.html")).toBe("board");
  expect(boardIdFromFile(`${"A".repeat(80)}.html`)).toMatch(/^[a-z0-9][a-z0-9-]{0,63}$/);
  const g = { x: 0, y: 0, w: 10, h: 10 };
  const parsed = parseIndex(JSON.stringify({ v: 3, title: "T", boards: { "top_bar.html": g, "TopBar.dc.html": g, "Extra.dc.html": g }, order: ["TopBar.dc.html", "top_bar.html", "Gone.dc.html"] }));
  expect(parsed.ok && parsed.index.boards.map(b => [b.id, b.file, b.title])).toEqual([
    ["top-bar", "TopBar.dc.html", "TopBar"], ["top-bar-2", "top_bar.html", "top_bar"], ["extra", "Extra.dc.html", "Extra"],
  ]);
});

test("other versions still fail naming the version; a malformed v3 index fails with a plain message", () => {
  for (const v of [2, 4]) {
    const r = parseIndex(JSON.stringify({ v, title: "T", boards: {} }));
    expect(r.ok).toBe(false);
    expect(!r.ok && r.error).toContain(`version ${v}`);
  }
  const bad = (raw: unknown, words: RegExp) => {
    const r = parseIndex(JSON.stringify(raw));
    expect(r.ok).toBe(false);
    expect(!r.ok && r.error).toMatch(words);
  };
  bad({ v: 3, title: "T", boards: [] }, /boards must be a map/);
  bad({ v: 3, title: "T", boards: { "A.dc.html": { x: 0, y: 0, w: 0, h: 10 } } }, /A\.dc\.html.*positive width and height/);
  bad({ v: 3, title: "T", boards: { "A.dc.html": { x: "0", y: 0, w: 1, h: 1 } } }, /A\.dc\.html.*numeric x and y/);
  bad({ v: 3, title: "T", boards: { "../A.html": { x: 0, y: 0, w: 1, h: 1 } } }, /\.\. segment/);
  bad({ v: 3, title: "T", boards: { "/abs/A.html": { x: 0, y: 0, w: 1, h: 1 } } }, /relative path/);
  bad({ v: 3, title: "T", boards: { "A.png": { x: 0, y: 0, w: 1, h: 1 } } }, /\.html/);
  // Unknown fields are ignored; a missing title gets a plain name.
  const lenient = parseIndex(JSON.stringify({ v: 3, boards: {}, attachments: { a: 1 }, future: true }));
  expect(lenient.ok && lenient.index.name).toBe("Claude Design export");
});

test("the real export in docs/design/project reads with all its boards (read only, nothing written)", () => {
  const before = hashes(REAL_EXPORT);
  const raw = JSON.parse(readFileSync(join(REAL_EXPORT, "canvas.json"), "utf8"));
  const parsed = parseIndex(readFileSync(join(REAL_EXPORT, "canvas.json"), "utf8"));
  expect(parsed.ok).toBe(true);
  if (!parsed.ok) return;
  expect(parsed.index.name).toBe(raw.title);
  expect(parsed.index.boards.map(b => b.file).sort()).toEqual(Object.keys(raw.boards).sort());
  expect(parsed.index.boards.slice(0, raw.order.length).map(b => b.file)).toEqual(raw.order);
  expect(new Set(parsed.index.boards.map(b => b.id)).size).toBe(parsed.index.boards.length);
  for (const b of parsed.index.boards) expect(existsSync(join(REAL_EXPORT, b.file))).toBe(true);
  expect(hashes(REAL_EXPORT)).toEqual(before);
});

// ---- canvas.project.open ----

test("an export opened without a mode is a conflict that explains the choice; nothing is registered", async () => {
  const ctx = fakeCtx();
  const root = exportCopy();
  const err = await rejects(callOp(ctx, "canvas.project.open", { path: root }, HUMAN), "conflict");
  expect(err.message).toBe("This folder was exported from Claude Design. It uses a newer file format than pacer edits. Open it read-only to look at the boards and comment, or import an editable copy next to it; the original is not changed.");
  expect(err.hint).toBe("pacer canvas open <path> --read-only, or pacer canvas open <path> --import");
  expect(err.data).toEqual({ choice: "claude_design_export", title: "Shell Parts", boards: 2, version: 3, edits_version: 1, import_path: `${root}-pacer` });
  expect((await callOp(ctx, "canvas.project.list", {}) as { projects: unknown[] }).projects).toEqual([]);
});

test("read_only opens the export: boards show, previews serve, list and get say read-only, every write is refused, comments work", async () => {
  const ctx = fakeCtx();
  const root = exportCopy();
  const before = hashes(root);
  const opened = await callOp(ctx, "canvas.project.open", { path: root, mode: "read_only" }, HUMAN) as Opened;
  const exportInfo = { format: "claude-design", version: 3, title: "Shell Parts" };
  expect(opened.read_only).toBe(true);
  expect(opened.export).toEqual(exportInfo);
  expect(opened.project.name).toBe("Shell Parts");
  expect(opened.project.indexError).toBeNull();
  expect(opened.boards.map(b => [b.id, b.status, b.problem ?? null])).toEqual([["top-bar", "draft", null], ["status-bar", "draft", null]]);
  const id = opened.project.id;
  const got = await callOp(ctx, "canvas.project.get", { id }, HUMAN) as Opened;
  expect([got.read_only, got.export]).toEqual([true, exportInfo]);
  const listed = await callOp(ctx, "canvas.project.list", {}) as { projects: { id: string; read_only?: true; export?: unknown; boards: number }[] };
  expect(listed.projects).toMatchObject([{ id, read_only: true, export: exportInfo, boards: 2 }]);
  // Opening it read-only again is idempotent.
  expect((await callOp(ctx, "canvas.project.open", { path: root, mode: "read_only" }, HUMAN) as Opened).project.id).toBe(id);

  // Previews serve the boards and the design system they load from ds/.
  const token = opened.project.token!;
  const preview = (path: string) => canvasPreviewRoute(new Request(`http://127.0.0.1/canvas-preview/${token}/base/${path}`), ctx)!;
  expect(preview("TopBar.dc.html").status).toBe(200);
  expect(await preview("ds/pacer/tokens.css").text()).toContain("--line");
  // The export is one tree: its support script and attachments serve too, not only ds/.
  expect(preview("support.js").status).toBe(200);
  expect(preview("assets/logo.svg").status).toBe(200);
  // Hidden files and folders are never served, even inside an export.
  writeFileSync(join(root, ".secret.json"), "{}");
  mkdirSync(join(root, ".config"), { recursive: true });
  writeFileSync(join(root, ".config", "x.json"), "{}");
  expect(preview(".secret.json").status).toBe(404);
  expect(preview(".config/x.json").status).toBe(404);
  rmSync(join(root, ".secret.json")); rmSync(join(root, ".config"), { recursive: true });

  const rev = got.project.rev;
  const refused = await rejects(callOp(ctx, "canvas.board.set", { id, board: "top-bar", expect_rev: rev, title: "Renamed" }, HUMAN), "not_allowed");
  expect(refused.message).toBe("This project is a read-only Claude Design export. Import a copy to change it.");
  expect(refused.hint).toBe("pacer canvas open <path> --import");
  await rejects(callOp(ctx, "canvas.board.remove", { id, board: "top-bar", expect_rev: rev }, HUMAN), "not_allowed");
  const hash = got.boards[0]!.hash!;
  await rejects(callOp(ctx, "canvas.board.restore", { id, board: "top-bar", hash, expect_rev: rev }, HUMAN), "not_allowed");
  expect(() => writeProjectIndex(ctx, id, undefined, { v: 1, name: "X", boards: [] })).toThrow(/read-only Claude Design export/);
  await rejects(callOp(ctx, "canvas.project.create", { path: root, name: "X" }, HUMAN), "conflict");

  // Comments live in pacer's state, not the folder.
  const anchor = { board: "top-bar", view: "base", file: "TopBar.dc.html", boardX: 1, boardY: 2 };
  const added = await callOp(ctx, "canvas.comment.add", { id, anchor, text: "Tighter spacing" }, HUMAN) as { thread: { id: string } };
  expect(added.thread.id).toBeString();
  expect(hashes(root)).toEqual(before);
});

test("a plugin's tools get an export's folder read only, and an ordinary project's read and write", async () => {
  const ctx = fakeCtx();
  const root = exportCopy();
  const id = (await callOp(ctx, "canvas.project.open", { path: root, mode: "read_only" }, HUMAN) as Opened).project.id;
  expect(canvasTreeRequests(ctx, { kind: "planner" }, undefined, id)).toEqual([{ name: projectTreeName(id), root, mode: "read" }]);
  const imported = await callOp(ctx, "canvas.project.open", { path: root, mode: "import" }, HUMAN) as Opened;
  expect(canvasTreeRequests(ctx, { kind: "planner" }, undefined, imported.project.id))
    .toEqual([{ name: projectTreeName(imported.project.id), root: `${root}-pacer`, mode: "read-write" }]);
});

test("import copies every file but canvas.json into <name>-pacer, writes a v1 index and opens it; the original is unchanged", async () => {
  const ctx = fakeCtx();
  const root = exportCopy();
  const before = hashes(root);
  const imported = await callOp(ctx, "canvas.project.open", { path: root, mode: "import" }, HUMAN) as Opened;
  const copy = `${root}-pacer`;
  expect(imported.imported_from).toBe(root);
  expect(imported.skipped).toEqual([]);
  expect(imported.read_only).toBeUndefined();
  expect(imported.project.root).toBe(copy);
  expect(imported.project.name).toBe("Shell Parts");
  expect(imported.boards.map(b => [b.id, b.file, b.problem ?? null])).toEqual([["top-bar", "TopBar.dc.html", null], ["status-bar", "StatusBar.dc.html", null]]);
  const copied = hashes(copy);
  for (const file of ["TopBar.dc.html", "StatusBar.dc.html", "support.js", join("ds", "pacer", "tokens.css"), join("assets", "logo.svg")]) {
    expect(copied[file]).toBe(before[file]!);
  }
  expect(Object.keys(copied).sort()).toEqual(Object.keys(before).sort());
  const index = JSON.parse(readFileSync(join(copy, "canvas.json"), "utf8"));
  expect(index).toEqual({
    v: 1, name: "Shell Parts", assets: "ds",
    boards: [
      { id: "top-bar", file: "TopBar.dc.html", title: "Title bar", x: 0, y: 0, w: 1440, h: 36, status: "draft" },
      { id: "status-bar", file: "StatusBar.dc.html", title: "Status bar", x: 0, y: 164, w: 1440, h: 40, status: "draft" },
    ],
  });
  // The copy is editable.
  const changed = await callOp(ctx, "canvas.board.set", { id: imported.project.id, board: "top-bar", expect_rev: imported.project.rev, title: "Top" }, HUMAN) as ProjectState;
  expect(changed.boards.find(b => b.id === "top-bar")!.title).toBe("Top");
  expect(hashes(root)).toEqual(before);

  // A second import takes the next free name, which the conflict also names.
  const err = await rejects(callOp(ctx, "canvas.project.open", { path: root }, HUMAN), "conflict");
  expect(err.data.import_path).toBe(`${root}-pacer-2`);
  const again = await callOp(ctx, "canvas.project.open", { path: root, mode: "import" }, HUMAN) as Opened;
  expect(again.project.root).toBe(`${root}-pacer-2`);
  expect(again.project.id).not.toBe(imported.project.id);
  expect(hashes(root)).toEqual(before);
});

test("import never follows or copies a link, and leaves no partial folder when a copy fails", async () => {
  const ctx = fakeCtx();
  const root = exportCopy();
  const outside = join(realpathSync(tmpDir()), "secret");
  mkdirSync(outside, { recursive: true });
  writeFileSync(join(outside, "loot.txt"), "outside the export");
  symlinkSync(outside, join(root, "ds", "linked"));
  symlinkSync(join(outside, "loot.txt"), join(root, "loot.txt"));
  const imported = await callOp(ctx, "canvas.project.open", { path: root, mode: "import" }, HUMAN) as Opened;
  expect(imported.skipped!.sort()).toEqual(["ds/linked", "loot.txt"]);
  const copy = imported.project.root;
  expect(existsSync(join(copy, "loot.txt"))).toBe(false);
  expect(existsSync(join(copy, "ds", "linked"))).toBe(false);

  // A file with a second hard link may be outside content: the import fails and removes its folder.
  const other = exportCopy();
  const { linkSync } = await import("node:fs");
  linkSync(join(outside, "loot.txt"), join(other, "hard.txt"));
  await rejects(callOp(ctx, "canvas.project.open", { path: other, mode: "import" }, HUMAN), "invalid_input");
  expect(existsSync(`${other}-pacer`)).toBe(false);
  expect(readdirSync(dirname(other)).filter(n => n.startsWith(basename(other)))).toEqual([basename(other)]);
});

test("a mode on a folder that is not an export is invalid_input", async () => {
  const ctx = fakeCtx();
  const root = join(realpathSync(tmpDir()), "design");
  mkdirSync(root, { recursive: true });
  writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: "Mine", boards: [] }));
  for (const mode of ["read_only", "import"]) {
    const err = await rejects(callOp(ctx, "canvas.project.open", { path: root, mode }, HUMAN), "invalid_input");
    expect(err.message).toContain("exported from Claude Design");
  }
  expect(existsSync(`${root}-pacer`)).toBe(false);
  // Without a mode it opens as before, with no read-only fields.
  const opened = await callOp(ctx, "canvas.project.open", { path: root }, HUMAN) as Opened;
  expect(opened.read_only).toBeUndefined();
  expect(opened.export).toBeUndefined();
});

test("an executor reads or imports an export only inside its own worktree", async () => {
  const ctx = fakeCtx();
  const worktree = realpathSync(tmpDir());
  const inside = join(worktree, "designs", "shell");
  mkdirSync(dirname(inside), { recursive: true });
  cpSync(FIXTURE, inside, { recursive: true });
  const outside = exportCopy();
  const task = createTask(ctx, { brief: { goal: "design", repo: worktree }, kind: null, requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, task.id, t => { t.state = "running"; t.worktree = worktree; });
  const executor: Ctx = { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: task.id } };
  for (const mode of ["read_only", "import"]) await rejects(callOp(executor, "canvas.project.open", { path: outside, mode }), "not_allowed");
  expect(existsSync(`${outside}-pacer`)).toBe(false);
  const imported = await callOp(executor, "canvas.project.open", { path: inside, mode: "import" }) as Opened;
  expect(imported.project.root).toBe(`${inside}-pacer`);
  expect(imported.boards.length).toBe(2);
});

// ---- CLI ----

test("pacer canvas open on an export without a flag explains the choice and prints both commands", async () => {
  const ctx = cliCtx();
  const root = exportCopy();
  const r = await canvasCmd(["open", root], ctx);
  expect(r.code).toBe(2);
  expect(r.err).toBe([
    "pacer: This folder was exported from Claude Design. It uses a newer file format than pacer edits. Open it read-only to look at the boards and comment, or import an editable copy next to it; the original is not changed.",
    `  pacer canvas open ${root} --read-only   look at the boards and comment on them`,
    `  pacer canvas open ${root} --import      make an editable copy next to it`,
  ].join("\n"));
  expect((await canvasCmd(["list", "--json"], ctx)).out).toContain(`"projects": []`);
});

test("pacer canvas open --read-only and --import; both together is a usage error", async () => {
  const ctx = cliCtx();
  const root = exportCopy();
  const both = await canvasCmd(["open", root, "--read-only", "--import"], ctx);
  expect(both.code).toBe(2);
  expect(both.err).toStartWith("pacer: usage: pacer canvas list | open <path> [--read-only | --import] |");
  const ro = await canvasCmd(["open", root, "--read-only"], ctx);
  expect(ro.code).toBe(0);
  expect(ro.out).toContain("top-bar");
  expect(ro.out).toContain(`read-only: exported from Claude Design as "Shell Parts"`);
  const json = JSON.parse((await canvasCmd(["open", root, "--read-only", "--json"], ctx)).out);
  expect(json.read_only).toBe(true);
  const imported = await canvasCmd(["open", root, "--import"], ctx);
  expect(imported.code).toBe(0);
  expect(imported.out).toContain(`imported from ${root} (the original is not changed)`);
  expect(lstatSync(`${root}-pacer`).isDirectory()).toBe(true);
});

test("an export whose canvas.json is broken or too large to parse is still read-only: no plugin tool may write it", async () => {
  const ctx = fakeCtx();
  const root = exportCopy();
  const id = (await callOp(ctx, "canvas.project.open", { path: root, mode: "read_only" }, HUMAN) as Opened).project.id;
  // A trailing comma: no longer JSON, still version 3 by its first bytes.
  writeFileSync(join(root, "canvas.json"), '{ "v": 3, "title": "Shell", "boards": {}, }');
  expect(canvasTreeRequests(ctx, { kind: "planner" }, undefined, id)).toEqual([{ name: projectTreeName(id), root, mode: "read" }]);
  expect(() => writeProjectIndex(ctx, id, undefined, { v: 1, name: "X", boards: [] })).toThrow(/read-only Claude Design export/);
});
