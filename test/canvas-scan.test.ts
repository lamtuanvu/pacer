import { expect, test } from "bun:test";
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fakeCtx, tmpDir } from "./helpers";
import { getProject, listRevisions, openProject } from "../src/canvas/store";
import { projectState, scanProject } from "../src/canvas/scan";
import { BOARD_FILE_LIMIT } from "../src/canvas/files";
import type { BoardEntry } from "../src/canvas/schema";

const entry = (id: string, file = `${id}.html`): BoardEntry => ({ id, file, title: id, x: 0, y: 0, w: 400, h: 300, status: "draft" });
const writeIndex = (root: string, boards: BoardEntry[]) =>
  writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: "App", boards }));

function setup(boards: BoardEntry[] = [entry("a")]) {
  const ctx = fakeCtx();
  const root = join(tmpDir(), "design", "app");
  mkdirSync(root, { recursive: true });
  writeIndex(root, boards);
  const project = openProject(ctx, { root, repo: null, relPath: null, name: "App" });
  return { ctx, root, project };
}

test("a new listed board file yields one revision by `file`; the same bytes again yield none", () => {
  const { ctx, root, project } = setup();
  writeFileSync(join(root, "a.html"), "<p>one</p>");
  const first = scanProject(ctx, project.id);
  expect(first.state.boards).toHaveLength(1);
  expect(first.state.boards[0]).toMatchObject({ id: "a", view: "base", incoming: false });
  expect(first.state.boards[0]!.hash).toMatch(/^[0-9a-f]{64}$/);
  expect(first.changed.boards).toHaveLength(1);
  const revs = listRevisions(ctx, project.id, "a.html");
  expect(revs).toHaveLength(1);
  expect(revs[0]).toMatchObject({ view: "base", author: "file", hash: first.state.boards[0]!.hash });

  writeFileSync(join(root, "a.html"), "<p>one</p>");
  const second = scanProject(ctx, project.id);
  expect(second.changed).toEqual({ boards: [], index: false });
  expect(listRevisions(ctx, project.id, "a.html")).toHaveLength(1);

  writeFileSync(join(root, "a.html"), "<p>two</p>");
  const third = scanProject(ctx, project.id);
  expect(third.changed.boards).toHaveLength(1);
  expect(listRevisions(ctx, project.id, "a.html")).toHaveLength(2);
});

test("a listed but absent file is reported as missing_file", () => {
  const { ctx, project } = setup([entry("b")]);
  const { state } = scanProject(ctx, project.id);
  expect(state.boards).toEqual([expect.objectContaining({ id: "b", hash: null, problem: "missing_file", incoming: false })]);
  expect(listRevisions(ctx, project.id, "b.html")).toEqual([]);
});

test("an oversized file is reported as too_large and records no revision", () => {
  const { ctx, root, project } = setup();
  writeFileSync(join(root, "a.html"), Buffer.alloc(BOARD_FILE_LIMIT + 1, 0x61));
  const { state } = scanProject(ctx, project.id);
  expect(state.boards[0]).toMatchObject({ id: "a", hash: null, problem: "too_large" });
  expect(listRevisions(ctx, project.id, "a.html")).toEqual([]);
});

test("a malformed canvas.json keeps the previous boards and sets indexError; fixing it clears the error", () => {
  const { ctx, root, project } = setup([entry("a"), entry("b")]);
  writeFileSync(join(root, "a.html"), "<p>a</p>");
  writeFileSync(join(root, "b.html"), "<p>b</p>");
  const good = scanProject(ctx, project.id);
  expect(good.state.boards.map(b => b.id)).toEqual(["a", "b"]);
  expect(good.state.project.indexError).toBeNull();

  writeFileSync(join(root, "canvas.json"), "{ not json");
  const bad = scanProject(ctx, project.id);
  expect(bad.state.boards.map(b => b.id)).toEqual(["a", "b"]);
  expect(bad.state.project.indexError).toBeTruthy();
  expect(bad.changed.index).toBe(true);
  expect(getProject(ctx, project.id)?.indexError).toBeTruthy();
  expect(projectState(ctx, project.id).boards.map(b => b.id)).toEqual(["a", "b"]);

  writeIndex(root, [entry("a")]);
  const fixed = scanProject(ctx, project.id);
  expect(fixed.state.project.indexError).toBeNull();
  expect(getProject(ctx, project.id)?.indexError).toBeNull();
  expect(fixed.state.boards.map(b => b.id)).toEqual(["a"]);
  expect(fixed.changed.index).toBe(true);
});

test("a missing project folder marks the base view missing without throwing; recreating it recovers", () => {
  const { ctx, root, project } = setup();
  writeFileSync(join(root, "a.html"), "<p>a</p>");
  scanProject(ctx, project.id);
  rmSync(root, { recursive: true, force: true });
  const gone = scanProject(ctx, project.id);
  expect(gone.state.views).toEqual([expect.objectContaining({ view: "base", state: "missing" })]);
  expect(gone.state.boards.map(b => b.id)).toEqual(["a"]);

  mkdirSync(root, { recursive: true });
  writeIndex(root, [entry("a")]);
  writeFileSync(join(root, "a.html"), "<p>a</p>");
  const back = scanProject(ctx, project.id);
  expect(back.state.views).toEqual([expect.objectContaining({ view: "base", state: "ok" })]);
  expect(back.state.boards[0]!.id).toBe("a");
  expect(back.state.boards[0]!.problem).toBeUndefined();
});

test("projectState returns the last scan without reading disk", () => {
  const { ctx, root, project } = setup();
  writeFileSync(join(root, "a.html"), "<p>a</p>");
  const { state } = scanProject(ctx, project.id);
  writeFileSync(join(root, "a.html"), "<p>changed</p>");
  expect(projectState(ctx, project.id).boards[0]!.hash).toBe(state.boards[0]!.hash);
});

test("scanning an unknown project throws not_found", () => {
  const ctx = fakeCtx();
  expect(() => scanProject(ctx, "cnv_aaaaaaaaaa")).toThrow(expect.objectContaining({ code: "not_found" }));
});
