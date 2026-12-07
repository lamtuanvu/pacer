// test/messaging-participants.test.ts
import { expect, test } from "bun:test";
import { fakeCtx, tmpDir } from "./helpers";
import { createTask, updateTask } from "../src/tasks/store";
import { registerWork, issueWorkGrant } from "../src/dispatch/work";
import { callerParticipant, isTop, localHuman, parentOf, relation, rootOf } from "../src/messaging/participants";

const input = (repo: string) => ({ brief: { goal: "g", repo }, kind: "feature", requestedExecutor: null, timeoutS: 600 });

function tree() {
  const ctx = fakeCtx(), repo = tmpDir();
  const top = createTask(ctx, input(repo)); updateTask(ctx, top.id, t => { t.origin = "external:claude-code"; t.state = "running"; });
  registerWork(ctx, top.id, { allowDelegation: true });
  const a = createTask(ctx, input(repo)); registerWork(ctx, a.id, {}, top.id);
  const b = createTask(ctx, input(repo)); registerWork(ctx, b.id, {}, top.id);
  const user = createTask(ctx, input(repo)); updateTask(ctx, user.id, t => { t.origin = "human"; });
  return { ctx, top, a, b, user };
}

test("parent, root and top follow work nodes, then origin", () => {
  const { ctx, top, a, user } = tree();
  expect(parentOf(ctx, `task:${a.id}`)).toBe(`task:${top.id}`);
  expect(parentOf(ctx, `task:${top.id}`)).toBe("external:claude-code");
  expect(rootOf(ctx, `task:${a.id}`)).toBe(`task:${top.id}`);
  expect(isTop(ctx, "external:claude-code")).toBe(true);
  expect(isTop(ctx, `task:${user.id}`)).toBe(true);
  expect(isTop(ctx, `task:${top.id}`)).toBe(false);
});

test("relations", () => {
  const { ctx, top, a, b, user } = tree();
  expect(relation(ctx, `task:${a.id}`, `task:${top.id}`)).toBe("parent");
  expect(relation(ctx, `task:${top.id}`, `task:${a.id}`)).toBe("child");
  expect(relation(ctx, `task:${a.id}`, `task:${b.id}`)).toBe("sibling");
  expect(relation(ctx, "external:claude-code", `task:${a.id}`)).toBe("descendant");
  expect(relation(ctx, `task:${a.id}`, "external:claude-code")).toBe("ancestor");
  expect(relation(ctx, "external:claude-code", `task:${user.id}`)).toBe("top_peer");
  expect(relation(ctx, `task:${a.id}`, `task:${user.id}`)).toBe("none");
});

test("caller identity comes from grant, role env, app auth, planner env, else a non-privileged local caller", () => {
  const { ctx, top } = tree();
  const token = issueWorkGrant(ctx, top.id, 1);
  expect(callerParticipant({ ...ctx, env: { PACER_WORK_GRANT: token, PACER_ROLE: "executor" } }).id).toBe(`task:${top.id}`);
  expect(callerParticipant({ ...ctx, env: { PACER_ROLE: "executor", PACER_TASK_ID: top.id } })).toEqual({ id: `task:${top.id}`, grant: null });
  expect(callerParticipant({ ...ctx, env: { CLAUDECODE: "1" } }, { appAuthenticated: true }).id).toBe("human");
  expect(callerParticipant({ ...ctx, env: { PACER_PLANNER_SESSION: "claude-code:abc-1" } }).id).toBe("external:claude-code:abc-1");
  expect(callerParticipant({ ...ctx, env: { CLAUDECODE: "1" } }).id).toBe("external:claude-code");
  expect(callerParticipant({ ...ctx, env: { CODEX_THREAD_ID: "x" } }).id).toBe("external:codex:x");
  expect(callerParticipant({ ...ctx, env: {} }).id).toBe("external:local");
  expect(callerParticipant({ ...ctx, env: {} }, { participant: "human" }).id).toBe("human");
  // An explicit participant never overrides a planner session's own identity.
  expect(callerParticipant({ ...ctx, env: { PACER_PLANNER_SESSION: "claude-code:abc-1" } }, { participant: "external:mcp" }).id).toBe("external:claude-code:abc-1");
  expect(callerParticipant({ ...ctx, env: { CODEX_SANDBOX: "seatbelt" } }, { participant: "human" }).id).toBe("external:codex");
});

test("the local human path needs a terminal and no executor or planner session", () => {
  const { ctx, top } = tree();
  expect(localHuman({ ...ctx, env: {} }, true)).toBe("human");
  expect(localHuman({ ...ctx, env: {} }, false)).toBeUndefined();
  expect(localHuman({ ...ctx, env: { PACER_ROLE: "executor", PACER_TASK_ID: top.id } }, true)).toBeUndefined();
  for (const env of [{ CLAUDECODE: "1" }, { PACER_PLANNER_SESSION: "claude-code:s" }, { CODEX_THREAD_ID: "t" }, { CODEX_SANDBOX: "seatbelt" }])
    expect(localHuman({ ...ctx, env }, true)).toBeUndefined();
  // An agent whose session pacer cannot name is not the person either; it stays the unprivileged local caller.
  for (const env of [{ CURSOR_AGENT: "1" }, { OPENCODE: "1" }, { AI_AGENT: "anything" }]) {
    expect(localHuman({ ...ctx, env }, true)).toBeUndefined();
    expect(callerParticipant({ ...ctx, env }, { participant: localHuman({ ...ctx, env }, true) }).id).toBe("external:local");
  }
  expect(localHuman({ ...ctx, env: { CURSOR_AGENT: "", CURSOR_TRACE_ID: "x" } }, true)).toBe("human");
  // CODEX_HOME only configures the Codex CLI; it does not mean a Codex session is running.
  expect(localHuman({ ...ctx, env: { CODEX_HOME: "/tmp/codex" } }, true)).toBe("human");
});

test("an unidentified local caller is not a top-level session", () => {
  const { ctx, user } = tree();
  expect(isTop(ctx, "external:local")).toBe(false);
  expect(relation(ctx, "external:local", `task:${user.id}`)).toBe("none");
});

test("planner session detection uses only known session variables", () => {
  const { ctx } = tree();
  for (const env of [{ CLAUDECODE: "0" }, { CLAUDECODE: "" }, { CLAUDECODE: "true" }, { CODEX_API_KEY: "k" }, { CODEX_CI: "1" }])
    expect(callerParticipant({ ...ctx, env }, { participant: "human" }).id).toBe("human");
  expect(callerParticipant({ ...ctx, env: { CODEX_THREAD_ID: "t" } }).id).toBe("external:codex:t");
  expect(callerParticipant({ ...ctx, env: { CODEX_SANDBOX: "seatbelt" } }).id).toBe("external:codex");
});
