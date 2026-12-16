import { expect, test } from "bun:test";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { plannerParticipant } from "../src/messaging/participants";
import { plannerSessionId, sessionHook } from "../src/messaging/identity";
import { fakeCtx, tmpDir } from "./helpers";

test("planner identity uses session environment and sanitizes ids", () => {
  expect(plannerParticipant({ PACER_PLANNER_SESSION: "claude-code:abc" })).toBe("external:claude-code:abc");
  expect(plannerParticipant({ CODEX_THREAD_ID: "t1" })).toBe("external:codex:t1");
  expect(plannerParticipant({ CLAUDECODE: "1" })).toBe("external:claude-code");
  expect(plannerSessionId("claude-code", "a/b c")).toBe("external:claude-code:a-b-c");
  expect(plannerSessionId("codex", "x".repeat(120))).toBe(`external:codex:${"x".repeat(96)}`);
  expect(plannerSessionId("codex", undefined)).toBe("external:codex");
});







test("SessionStart does not export an identity for a different configured planner", async () => {
  const dir = tmpDir(), file = join(dir, "env");
  writeFileSync(file, "existing=1\n");
  const ctx = fakeCtx({ env: { CLAUDE_ENV_FILE: file } });
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: codex\nproviders: {claude-code: {}, codex: {}}\n");
  expect(await sessionHook(ctx, "claude-code", { session_id: "abc" }, async () => "status")).toEqual({ out: "status" });
  expect(readFileSync(file, "utf8")).toBe("existing=1\n");
});
