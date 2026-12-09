import { afterEach as afterUsageFixture } from "bun:test";
import { fakeCtx, cleanupUsageFixtures } from "./usage-plugin-fixtures";
afterUsageFixture(cleanupUsageFixtures);
import { expect, test } from "bun:test";
import { readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { captureClaudeStreamUsage, captureClaudeStreamUsageFile, claudeResultFromStream } from "../src/usage/claude";
import { validateStrategy } from "../src/config/strategy";
import { readAccountLedger } from "../src/usage/owner";
import { DEFAULT_CLAUDE } from "./usage-ledger-fixtures";


/** What the account shows after a capture: the reading filed in the usage ledger under its login or folder. */
const filed = (ctx: Parameters<typeof readAccountLedger>[0], account: Parameters<typeof readAccountLedger>[1]) => readAccountLedger(ctx, account);

test("Claude stream quota events populate only the selected account without credentials", async () => {
  const ctx = fakeCtx();
  const account = validateStrategy({planner: "claude-code", accounts: {
    main: {kind: "claude"}, work: {kind: "claude", home: "~/.claude-work"},
  }}, "test").accounts.work;
  const stream = ["broken JSON", JSON.stringify({type: "rate_limit_event", session_id: "private-session", rate_limit_info: {
    status: "allowed_warning", unifiedWindows: {
      seven_day: {utilization: 0.94, resetsAt: ctx.now + 86400},
      five_hour: {utilization: 0, resetsAt: ctx.now + 3600},
    },
  }})].join("\n");
  expect(captureClaudeStreamUsage(ctx, account, stream)).toBe(true);
  const reading = filed(ctx, account);
  expect(reading.windows.map(w => w.usedPct)).toEqual([94, 0]);
  expect(reading.capturedAt).toBe(ctx.now);
  const dir = join(ctx.pacerHome, "usage", "claude"), files = readdirSync(dir);
  expect(files).toHaveLength(1);
  expect(statSync(join(dir, files[0]!)).mode & 0o777).toBe(0o600);
  expect(statSync(dir).mode & 0o777).toBe(0o700);
  expect(filed(ctx, DEFAULT_CLAUDE).capturedAt).toBeNull();
  expect(readFileSync(join(dir, files[0]!), "utf8")).not.toContain("private-session");
  // The old per-account cache file is no longer written.
  expect(() => readdirSync(join(ctx.pacerHome, "cache"))).toThrow();
  expect(captureClaudeStreamUsage(ctx, account, JSON.stringify({type: "rate_limit_event", rate_limit_info: {
    unifiedWindows: {seven_day: {utilization: 42}},
  }}))).toBe(false);
  expect(filed(ctx, account).windows[0].usedPct).toBe(94);
  expect(captureClaudeStreamUsage(ctx, account, JSON.stringify({type: "rate_limit_event", rate_limit_info: {
    rateLimitType: "seven_day", utilization: 0.01,
  }}))).toBe(false);
  expect(filed(ctx, account).windows.map(w => w.usedPct)).toEqual([94, 0]);
});

test("a unified weekly-only Claude event is a complete reading (Claude Code 2.1.332 sends no five_hour window)", async () => {
  const ctx = fakeCtx();
  const account = validateStrategy({planner: "claude-code", accounts: {
    main: {kind: "claude"}, work: {kind: "claude", home: "~/.claude-work"},
  }}, "test").accounts.work;
  const event = (unifiedWindows: Record<string, unknown>) => JSON.stringify({type: "rate_limit_event", rate_limit_info: {
    status: "allowed", resetsAt: ctx.now + 86400, rateLimitType: "seven_day", overageStatus: "rejected", isUsingOverage: false, unifiedWindows,
  }});
  expect(captureClaudeStreamUsage(ctx, account, event({
    seven_day: {utilization: 0.2, resetsAt: ctx.now + 86400}, five_hour: {utilization: 0.3, resetsAt: ctx.now + 3600},
  }))).toBe(true);
  // Captured verbatim in shape from `claude -p --output-format stream-json` 2.1.332.
  const later = { ...ctx, now: ctx.now + 60 };
  expect(captureClaudeStreamUsage(later, account, event({
    seven_day: {utilization: 0.47, resetsAt: ctx.now + 86400, status: "allowed"},
    seven_day_overage_included: {utilization: 0.73, resetsAt: ctx.now + 86400, status: "allowed"},
  }))).toBe(true);
  const reading = filed(later, account);
  // The weekly figure is the new one. The 5h figure the event left out is not given the new time:
  // it is carried as a reading of its own, earlier capture.
  expect(reading.windows.map(w => [w.name, w.usedPct])).toEqual([["weekly", 47]]);
  expect(reading.capturedAt).toBe(later.now);
  expect((reading.alternatives ?? []).map(r => [r.capturedAt, r.windows.map(w => [w.name, w.usedPct])])).toEqual([[ctx.now, [["5h", 30]]]]);
  expect(captureClaudeStreamUsage(later, account, event({five_hour: {utilization: 0.1, resetsAt: ctx.now + 3600}}))).toBe(false);
  // An empty unified list does not vouch for a separate single-window event.
  expect(captureClaudeStreamUsage(ctx, account, [JSON.stringify({type: "rate_limit_event", rate_limit_info: {unifiedWindows: {}}}),
    JSON.stringify({type: "rate_limit_event", rate_limit_info: {rateLimitType: "seven_day", utilization: 0.9}})].join("\n"))).toBe(false);
  expect(filed(later, account).windows.map(w => w.usedPct)).toEqual([47]);
});

test("completed Claude stream refreshes the named account and keeps the readable result", async () => {
  const ctx = fakeCtx();
  const account = validateStrategy({planner: "claude-code", accounts: {
    main: {kind: "claude"}, work: {kind: "claude", home: "~/.claude-work"},
  }}, "test").accounts.work;
  const path = join(ctx.home, "stdout");
  writeFileSync(path, [
    JSON.stringify({type: "assistant", message: {content: [{type: "text", text: "intermediate"}]}}),
    JSON.stringify({type: "rate_limit_event", rate_limit_info: {unifiedWindows: {
      seven_day: {utilization: 0.57, resetsAt: ctx.now + 86400},
      five_hour: {utilization: 0.12, resetsAt: ctx.now + 3600},
    }}}),
    JSON.stringify({type: "result", result: "Finished the task"}),
  ].join("\n"));
  expect(await captureClaudeStreamUsageFile(ctx, account, path)).toBe(true);
  expect(filed(ctx, account).windows.map(w => w.usedPct)).toEqual([57, 12]);
  expect(filed(ctx, DEFAULT_CLAUDE).capturedAt).toBeNull();
  expect(claudeResultFromStream(await Bun.file(path).text())).toBe("Finished the task");
});
