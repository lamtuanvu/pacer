import { expect, test } from "bun:test";
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { fakeCtx } from "./helpers";
import { createTask, updateTask } from "../src/tasks/store";
import { openProject } from "../src/canvas/store";
import { ATTACH_STALE_S, attach, attachmentOf, detach, isWaiting, markWaiting, renew } from "../src/canvas/attach";

const setup = () => {
  const ctx = fakeCtx();
  const project = openProject(ctx, { root: "/proj/a", repo: null, relPath: null, name: "A" });
  return { ctx, id: project.id };
};
const code = (fn: () => unknown): { code?: string; message?: string } => {
  try { fn(); } catch (e) { return e as { code?: string; message?: string }; }
  return {};
};
const cc = { kind: "session", ref: "s1", participant: "external:claude-code" } as const;

test("an executor attaches as its task", () => {
  const { ctx, id } = setup();
  const a = attach(ctx, id, "base", { kind: "task", ref: "t-1", participant: "executor:t-1" });
  expect(a.lease).toMatch(/^cat_[a-z2-7]{10}$/);
  expect([a.kind, a.taskId, a.hookFamily, a.attachedAt, a.lastSeenAt]).toEqual(["task", "t-1", null, ctx.now, ctx.now]);
});

test("a planner session attaches as a session with its hook family", () => {
  const { ctx, id } = setup();
  const a = attach(ctx, id, "base", cc);
  expect([a.kind, a.taskId, a.hookFamily, a.participant]).toEqual(["session", null, "claude-code", "external:claude-code"]);
  expect(attach(ctx, id, "task:x", { kind: "session", ref: "c", participant: "external:codex" }).hookFamily).toBe("codex");
});

test("a second attach conflicts, naming the holder and lease age, even for the same participant", () => {
  const { ctx, id } = setup();
  attach(ctx, id, "base", cc);
  ctx.now += 12;
  const other = code(() => attach(ctx, id, "base", { kind: "session", ref: "s2", participant: "pacer-assistant" }));
  expect(other.code).toBe("conflict");
  expect(other.message).toContain("external:claude-code");
  expect(other.message).toContain("12s");
  expect(code(() => attach(ctx, id, "base", { ...cc, ref: "s2" })).code).toBe("conflict");
});

test("presenting the current lease renews it", () => {
  const { ctx, id } = setup();
  const a = attach(ctx, id, "base", cc);
  ctx.now += 50;
  const again = attach(ctx, id, "base", cc, a.lease);
  expect([again.lease, again.attachedAt, again.lastSeenAt]).toEqual([a.lease, a.attachedAt, ctx.now]);
  expect(renew(ctx, id, "base", a.lease).lastSeenAt).toBe(ctx.now);
  ctx.now += 50;
  expect(code(() => attach(ctx, id, "base", { ...cc, ref: "s2" })).code).toBe("conflict");
});

test("a lease not renewed for 60 s is replaced", () => {
  const { ctx, id } = setup();
  const a = attach(ctx, id, "base", cc);
  ctx.now += ATTACH_STALE_S - 1;
  expect(attachmentOf(ctx, id, "base")!.stale).toBe(false);
  ctx.now += 1;
  expect(attachmentOf(ctx, id, "base")!.stale).toBe(true);
  const b = attach(ctx, id, "base", { kind: "session", ref: "s2", participant: "external:codex" });
  expect(b.lease).not.toBe(a.lease);
  expect(attachmentOf(ctx, id, "base")!.participant).toBe("external:codex");
  expect(code(() => detach(ctx, id, "base", a.lease)).code).toBe("not_allowed");
});

test("detach needs the holder's lease and then frees the view", () => {
  const { ctx, id } = setup();
  const a = attach(ctx, id, "base", cc);
  expect(code(() => detach(ctx, id, "base", "cat_aaaaaaaaaa")).code).toBe("not_allowed");
  expect(code(() => markWaiting(ctx, id, "base", "cat_aaaaaaaaaa", 5)).code).toBe("not_allowed");
  expect(attachmentOf(ctx, id, "base")).not.toBeNull();
  detach(ctx, id, "base", a.lease);
  expect(attachmentOf(ctx, id, "base")).toBeNull();
  detach(ctx, id, "base", a.lease);
  expect(attach(ctx, id, "base", { ...cc, ref: "s2" }).lease).not.toBe(a.lease);
});

test("an accepted task keeps its attachment; attachmentOf reports the holder state", () => {
  const { ctx, id } = setup();
  const worktree = join(ctx.home, "wt");
  mkdirSync(worktree);
  const t = createTask(ctx, { brief: { goal: "x", repo: "/proj/a" }, kind: null, requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, t.id, x => { x.state = "running"; x.worktree = worktree; });
  attach(ctx, id, `task:${t.id}`, { kind: "task", ref: t.id, participant: `executor:${t.id}` });
  expect(attachmentOf(ctx, id, `task:${t.id}`)!.holder).toEqual({ taskState: "running", worktreeExists: true });
  updateTask(ctx, t.id, x => { x.state = "accepted" as never; x.worktree = join(ctx.home, "gone"); });
  const info = attachmentOf(ctx, id, `task:${t.id}`)!;
  expect(info.holder).toEqual({ taskState: "accepted", worktreeExists: false });
  expect(info.taskId).toBe(t.id);
});

test("waiting ends at the wait deadline or one stale window after the last renewal", () => {
  const { ctx, id } = setup();
  const a = attach(ctx, id, "base", cc);
  const t0 = ctx.now;
  expect(isWaiting(attachmentOf(ctx, id, "base")!, ctx.now)).toBe(false);
  markWaiting(ctx, id, "base", a.lease, t0 + 300);
  let cur = attachmentOf(ctx, id, "base")!;
  expect(cur.waitingUntil).toBe(t0 + 300);
  expect(isWaiting(cur, t0 + 59)).toBe(true);
  expect(isWaiting(cur, t0 + 60)).toBe(false);
  ctx.now = t0 + 50;
  renew(ctx, id, "base", a.lease);
  cur = attachmentOf(ctx, id, "base")!;
  expect(isWaiting(cur, t0 + 109)).toBe(true);
  markWaiting(ctx, id, "base", a.lease, t0 + 80);
  expect(isWaiting(attachmentOf(ctx, id, "base")!, t0 + 80)).toBe(false);
  markWaiting(ctx, id, "base", a.lease, null);
  expect(attachmentOf(ctx, id, "base")!.waitingUntil).toBeNull();
});
