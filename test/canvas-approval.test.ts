// Approval is the person's and is recorded in the service against the board's content (ruling R20, ADR 0033 decision 8).
import { expect, test } from "bun:test";
import { mkdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { callOp } from "../src/api/ops";
import { APPROVAL_NOTES, type BoardState, type ProjectState } from "../src/canvas/scan";
import { createTask, updateTask } from "../src/tasks/store";
import type { Ctx } from "../src/types";
import { fakeCtx, tmpDir } from "./helpers";

const HUMAN = { participant: "human" };
const entry = (id: string, status = "draft") => ({ id, file: `${id}.html`, title: id, x: 0, y: 0, w: 400, h: 300, status });

async function fixture(status = "draft") {
  const ctx = fakeCtx();
  const root = join(realpathSync(tmpDir()), "design", "app");
  mkdirSync(root, { recursive: true });
  writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: "App", boards: [entry("a", status), entry("b")] }));
  writeFileSync(join(root, "a.html"), "<p>a one</p>");
  writeFileSync(join(root, "b.html"), "<p>b</p>");
  const state = await callOp(ctx, "canvas.project.open", { path: root }, HUMAN) as ProjectState;
  return { ctx, root, id: state.project.id, state };
}
const get = (ctx: Ctx, id: string) => callOp(ctx, "canvas.project.get", { id }) as Promise<ProjectState>;
const board = (s: ProjectState, id: string, view = "base"): BoardState => s.boards.find(b => b.id === id && b.view === view)!;

test("approved written into canvas.json by an agent is shown as ready with a note", async () => {
  const { ctx, root, id } = await fixture();
  const index = JSON.parse(readFileSync(join(root, "canvas.json"), "utf8"));
  index.boards[0].status = "approved";
  writeFileSync(join(root, "canvas.json"), JSON.stringify(index));
  const a = board(await get(ctx, id), "a");
  expect(a.status).toBe("ready");
  expect(a.status_note).toBe(APPROVAL_NOTES.file);
});

test("the person's approval holds until the content changes; another status clears it", async () => {
  const { ctx, root, id, state } = await fixture();
  const approved = await callOp(ctx, "canvas.board.set", { id, board: "a", expect_rev: state.project.rev, status: "approved" }, HUMAN) as ProjectState;
  expect(board(approved, "a")).toMatchObject({ status: "approved" });
  expect(board(approved, "a").status_note).toBeUndefined();

  // A content change lapses it.
  writeFileSync(join(root, "a.html"), "<p>a two</p>");
  const lapsed = board(await get(ctx, id), "a");
  expect(lapsed).toMatchObject({ status: "ready", status_note: APPROVAL_NOTES.lapsed });

  // Approving again records the new content.
  const again = await callOp(ctx, "canvas.board.set", { id, board: "a", expect_rev: (await get(ctx, id)).project.rev, status: "approved" }, HUMAN) as ProjectState;
  expect(board(again, "a").status).toBe("approved");

  // Ready through the operation clears the record: writing approved back into the file does not restore it.
  const ready = await callOp(ctx, "canvas.board.set", { id, board: "a", expect_rev: again.project.rev, status: "ready" }, HUMAN) as ProjectState;
  expect(board(ready, "a").status).toBe("ready");
  const index = JSON.parse(readFileSync(join(root, "canvas.json"), "utf8"));
  index.boards[0].status = "approved";
  writeFileSync(join(root, "canvas.json"), JSON.stringify(index));
  expect(board(await get(ctx, id), "a")).toMatchObject({ status: "ready", status_note: APPROVAL_NOTES.file });
});

test("a task view never shows approved from its file", async () => {
  const ctx = fakeCtx();
  const repo = realpathSync(tmpDir());
  const root = join(repo, "design", "app");
  mkdirSync(root, { recursive: true });
  writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: "App", boards: [entry("a")] }));
  writeFileSync(join(root, "a.html"), "<p>a</p>");
  const git = (cwd: string, ...args: string[]) => expect(Bun.spawnSync(["git", "-c", "user.email=t@t", "-c", "user.name=t", "-c", "commit.gpgsign=false", ...args], { cwd }).exitCode).toBe(0);
  git(repo, "init", "-q", "-b", "main");
  git(repo, "add", ".");
  git(repo, "commit", "-q", "-m", "init");
  const wt = join(realpathSync(tmpDir()), "wt");
  git(repo, "worktree", "add", "-q", "-b", "task", wt);
  writeFileSync(join(wt, "design", "app", "a.html"), "<p>a by the task</p>");
  writeFileSync(join(wt, "design", "app", "canvas.json"), JSON.stringify({ v: 1, name: "App", boards: [entry("a", "approved")] }));
  const task = createTask(ctx, { brief: { goal: "design", repo }, kind: null, requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, task.id, t => { t.state = "running"; t.executor = "codex"; t.worktree = wt; });
  const state = await callOp(ctx, "canvas.project.open", { path: root }, HUMAN) as ProjectState;
  expect(board(state, "a", `task:${task.id}`)).toMatchObject({ incoming: true, status: "ready", status_note: APPROVAL_NOTES.task });
});
