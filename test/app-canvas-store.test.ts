/** The canvas store: project state from canvas.project.get, live entity events and conflicts on writes. */
import { expect, test } from "bun:test";
import { canvasStore } from "../app/src/data/canvas";
import { ApiError } from "../app/src/data/api";
import type { ApiEvent } from "../src/api/protocol";
import { boardState, fakeClient, OTHER_ID, PROJECT_ID, projectState } from "./app-canvas-fixtures";

const event = (type: ApiEvent["type"], data: unknown, seq = 10): ApiEvent => ({ seq, at: 1, type, data });

async function opened(handlers: Parameters<typeof fakeClient>[0] = {}) {
  const fake = fakeClient({ "canvas.project.get": () => projectState(), ...handlers });
  const store = canvasStore(fake.client);
  await store.open(PROJECT_ID);
  return { ...fake, store };
}

test("open loads the project state with its preview base", async () => {
  const { store, calls } = await opened();
  expect(calls).toEqual([{ op: "canvas.project.get", params: { id: PROJECT_ID } }]);
  expect(store.state.value?.preview_base).toBe("/canvas-preview/tok/");
  expect(store.state.value?.boards.map(b => b.id)).toEqual(["sign-in-a", "pricing"]);
});

test("a canvas_board event replaces only that board", async () => {
  const { store } = await opened();
  const before = store.state.value!;
  const pricing = before.boards[1];
  store.applyEvent(event("canvas_board", { projectId: PROJECT_ID, ...boardState("sign-in-a", { title: "Sign in · A", status: "approved", hash: "b".repeat(64) }) }));
  const after = store.state.value!;
  expect(after.boards.map(b => b.id)).toEqual(["sign-in-a", "pricing"]);
  expect(after.boards[0]!.status).toBe("approved");
  expect(after.boards[0]!.hash).toBe("b".repeat(64));
  // The other board is the same object: nothing else re-renders.
  expect(after.boards[1]).toBe(pricing);
  expect(after.project).toBe(before.project);
  expect(after.preview_base).toBe(before.preview_base);
});

test("a canvas_board event adds a new incoming board and removes a deleted one", async () => {
  const { store } = await opened();
  store.applyEvent(event("canvas_board", { projectId: PROJECT_ID, ...boardState("sign-in-a", { view: "task:t1", incoming: true, author: "codex" }) }));
  expect(store.state.value!.boards.map(b => `${b.view}/${b.id}`)).toEqual(["base/sign-in-a", "base/pricing", "task:t1/sign-in-a"]);
  store.applyEvent(event("canvas_board", { id: `${PROJECT_ID}/base/pricing`, removed: true }, 11));
  expect(store.state.value!.boards.map(b => `${b.view}/${b.id}`)).toEqual(["base/sign-in-a", "task:t1/sign-in-a"]);
  // The {kind, id, value} envelope form is accepted too.
  store.applyEvent(event("canvas_board", { kind: "canvas_board", id: `${PROJECT_ID}/task:t1/sign-in-a`, removed: true }, 12));
  expect(store.state.value!.boards.map(b => `${b.view}/${b.id}`)).toEqual(["base/sign-in-a"]);
});

test("an event for another project is ignored", async () => {
  const { store } = await opened();
  const before = store.state.value;
  store.applyEvent(event("canvas_board", { projectId: OTHER_ID, ...boardState("sign-in-a", { status: "approved" }) }));
  store.applyEvent(event("canvas_board", { id: `${OTHER_ID}/base/pricing`, removed: true }));
  store.applyEvent(event("canvas_project", { id: OTHER_ID, name: "Other", root: "/tmp/o", rev: 9, index_error: "bad", boards: 0, views: [] }));
  expect(store.state.value).toBe(before);
});

test("a canvas_project event updates the open project and the project list", async () => {
  const { store } = await opened({ "canvas.project.list": () => ({ projects: [{ id: PROJECT_ID, name: "Sign-up flow", root: "/tmp/a", rev: 3, boards: 2, index_error: null }] }) });
  await store.list();
  store.applyEvent(event("canvas_project", { id: PROJECT_ID, name: "Sign-up", root: "/tmp/a", rev: 4, index_error: "Unexpected token", boards: 2, views: projectState().views }));
  expect(store.state.value!.project.rev).toBe(4);
  expect(store.state.value!.project.indexError).toBe("Unexpected token");
  expect(store.state.value!.project.name).toBe("Sign-up");
  expect(store.projects.value[0]!.rev).toBe(4);
  store.applyEvent(event("canvas_project", { id: PROJECT_ID, removed: true }, 11));
  expect(store.projects.value).toEqual([]);
  expect(store.state.value).toBeNull();
});

test("setBoard sends expect_rev and adopts the settled state", async () => {
  const { store, calls } = await opened({ "canvas.board.set": p => {
    const { preview_base: _drop, ...state } = projectState({ rev: 4, boards: [boardState("sign-in-a", { status: "approved" })] });
    expect(p).toEqual({ id: PROJECT_ID, board: "sign-in-a", expect_rev: 3, status: "approved" });
    return state;
  } });
  await store.setBoard("sign-in-a", { status: "approved" });
  expect(calls.map(c => c.op)).toEqual(["canvas.project.get", "canvas.board.set"]);
  expect(store.state.value!.project.rev).toBe(4);
  expect(store.state.value!.preview_base).toBe("/canvas-preview/tok/");
  expect(store.message.value).toBeNull();
});

test("a conflict from setBoard refetches and surfaces a message", async () => {
  let gets = 0;
  const { store, calls } = await opened({
    "canvas.project.get": () => projectState({ rev: ++gets === 1 ? 3 : 7 }),
    "canvas.board.set": () => { throw new ApiError("conflict", "canvas project is at revision 7, not 3"); },
  });
  await store.setBoard("sign-in-a", { status: "ready" });
  expect(calls.map(c => c.op)).toEqual(["canvas.project.get", "canvas.board.set", "canvas.project.get"]);
  expect(store.state.value!.project.rev).toBe(7);
  expect(store.message.value).toContain("changed");
});

test("other write failures surface their message without a refetch", async () => {
  const { store, calls } = await opened({ "canvas.board.set": () => { throw new ApiError("not_allowed", "agent callers cannot approve"); } });
  await store.setBoard("sign-in-a", { status: "approved" });
  expect(calls.map(c => c.op)).toEqual(["canvas.project.get", "canvas.board.set"]);
  expect(store.message.value).toContain("agent callers cannot approve");
});

test("subscribers hear every change of a signal", async () => {
  const { store } = await opened();
  const seen: number[] = [];
  const off = store.state.subscribe(v => seen.push(v?.boards.length ?? -1));
  store.applyEvent(event("canvas_board", { id: `${PROJECT_ID}/base/pricing`, removed: true }));
  off();
  store.applyEvent(event("canvas_board", { id: `${PROJECT_ID}/base/sign-in-a`, removed: true }));
  expect(seen).toEqual([1]);
});

test("canvas_project events keep the project list live with no project open", async () => {
  const { client } = fakeClient({ "canvas.project.list": () => ({ projects: [{ id: PROJECT_ID, name: "Sign-up flow", root: "/tmp/a", rev: 3, boards: 2, index_error: null }] }) });
  const store = canvasStore(client);
  await store.list();
  store.applyEvent(event("canvas_project", { id: OTHER_ID, name: "Pricing", root: "/tmp/p", rev: 1, index_error: null, boards: 1, views: [] }));
  expect(store.projects.value.map(p => [p.id, p.name])).toEqual([[PROJECT_ID, "Sign-up flow"], [OTHER_ID, "Pricing"]]);
  store.applyEvent(event("canvas_project", { kind: "canvas_project", id: PROJECT_ID, removed: true }, 11));
  expect(store.projects.value.map(p => p.id)).toEqual([OTHER_ID]);
  expect(store.state.value).toBeNull();
});

test("a failed project list is reported in listError, not thrown", async () => {
  const { client } = fakeClient({ "canvas.project.list": () => { throw new ApiError("unavailable", "service is restarting"); } });
  const store = canvasStore(client);
  await store.list();
  expect(store.listError.value).toContain("service is restarting");
  expect(store.projects.value).toEqual([]);
});

test("a canvas_project event carries the index's sections and the base branch into the open project", async () => {
  const { store } = await opened();
  store.applyEvent(event("canvas_project", { id: PROJECT_ID, name: "Sign-up flow", root: "/tmp/a", rev: 4, index_error: null, boards: 2, views: projectState().views,
    sections: [{ id: "sign-in", title: "Sign in" }], branch: "design/signup" }));
  expect(store.state.value!.sections).toEqual([{ id: "sign-in", title: "Sign in" }]);
  expect(store.state.value!.branch).toBe("design/signup");
});

test("a canvas_project event older than the held revision is ignored; a gap refetches the project (R21)", async () => {
  const { store, calls } = await opened({ "canvas.project.list": () => ({ projects: [{ id: PROJECT_ID, name: "Sign-up flow", root: "/tmp/a", rev: 3, boards: 2, index_error: null }] }) });
  await store.list();
  const project = (rev: number, name: string) => event("canvas_project", { id: PROJECT_ID, name, root: "/tmp/a", rev, index_error: null, boards: 2, views: projectState().views });
  store.applyEvent(project(4, "Newer"));
  store.applyEvent(project(3, "Older"));
  expect(store.state.value!.project).toMatchObject({ rev: 4, name: "Newer" });
  expect(store.projects.value[0]).toMatchObject({ rev: 4, name: "Newer" });
  const gets = () => calls.filter(c => c.op === "canvas.project.get").length;
  const before = gets();
  store.applyEvent(project(9, "Jumped"));
  expect(gets()).toBe(before + 1);
});
