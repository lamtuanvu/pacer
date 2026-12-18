import { expect, test } from "bun:test";
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { captureClaudeRateLimits, statusLine } from "../src/install/statusline";
import { fakeCtx } from "./helpers";
import { readAccountLedger } from "../src/usage/owner";
import { DEFAULT_CLAUDE } from "./usage-ledger-fixtures";

const oldCache = (ctx: { pacerHome: string }) => join(ctx.pacerHome, "cache", "claude-rate-limits.json");

test("status line captures Claude limits before rendering the weekly ON_PACE budget", async () => {
  const ctx = fakeCtx();
  mkdirSync(ctx.pacerHome, { recursive: true });
  await Bun.write(join(ctx.pacerHome, "strategy.yaml"), `
planner: claude-code
providers:
  claude-code: {usage: quota}
`);
  const rateLimits = {
    five_hour: { used_percentage: 12, resets_at: ctx.now + 3600 },
    seven_day: { used_percentage: 40, resets_at: ctx.now + 3 * 86400 },
  };

  const line = (await statusLine(ctx, JSON.stringify({ rate_limits: rateLimits })))
    .replace(/\x1b\[[0-9;]*m/g, "");

  expect(line).toContain("Claude Code 40%·49");
  expect(readAccountLedger(ctx, DEFAULT_CLAUDE)).toMatchObject({ capturedAt: ctx.now, source: "status-line", windows: [
    { name: "weekly", usedPct: 40, resetsAt: ctx.now + 3 * 86400, lengthS: 604800, paced: true },
    { name: "5h", usedPct: 12, resetsAt: ctx.now + 3600, lengthS: 18000, paced: false }] });
  // Claude Code also sends reset times as ISO text.
  const later = { ...ctx, now: ctx.now + 60 };
  captureClaudeRateLimits(later, JSON.stringify({ rate_limits: { seven_day: { used_percentage: 41, resets_at: "2033-01-01T00:00:00Z" } } }));
  expect(readAccountLedger(later, DEFAULT_CLAUDE).windows[0]).toMatchObject({ name: "weekly", usedPct: 41, resetsAt: Date.parse("2033-01-01T00:00:00Z") / 1000 });
  expect(existsSync(oldCache(ctx))).toBe(false);
});

test("capture returns true and files the windows pacer names with the current timestamp", async () => {
  const ctx = fakeCtx();
  const rateLimits = {
    seven_day: { used_percentage: 40 },
    seven_day_sonnet: { used_percentage: 5 },
    captured_at: 1,
  };
  expect(captureClaudeRateLimits(ctx, JSON.stringify({ rate_limits: rateLimits }))).toBe(true);
  // The time is pacer's own; a captured_at in the input is not trusted, and windows pacer does not name are left out.
  const reading = readAccountLedger(ctx, DEFAULT_CLAUDE);
  expect(reading.capturedAt).toBe(ctx.now);
  expect(reading.windows.map(w => [w.name, w.usedPct])).toEqual([["weekly", 40]]);
});

test("capture ignores malformed input and absent or non-object weekly limits", () => {
  const ctx = fakeCtx();
  for (const stdin of ["not JSON", "null", "{}", '{"rate_limits":null}',
    '{"rate_limits":{"seven_day":null}}', '{"rate_limits":{"seven_day":[]}}',
    '{"rate_limits":{"seven_day":40}}']) {
    expect(captureClaudeRateLimits(ctx, stdin)).toBe(false);
  }
  expect(existsSync(join(ctx.pacerHome, "usage"))).toBe(false);
});

test("non-JSON stdin with no strategy returns the budget fallback without saving a reading", async () => {
  const ctx = fakeCtx();
  expect(await statusLine(ctx, "not JSON")).toContain("◆ Budget ? (no strategy found");
  expect(existsSync(join(ctx.pacerHome, "usage"))).toBe(false);
});

test("status line errors include only the first line of the message", async () => {
  const ctx = fakeCtx();
  mkdirSync(ctx.pacerHome, { recursive: true });
  const path = join(ctx.pacerHome, "strategy.yaml");
  await Bun.write(path, "planner: invalid\nproviders: {}\n");
  expect(await statusLine(ctx, "{}")).toBe(`◆ Budget ? (invalid strategy ${path}:)`);
});

test("a reading that cannot be saved preserves the rendered budget line", async () => {
  const ctx = fakeCtx();
  mkdirSync(ctx.pacerHome, { recursive: true });
  await Bun.write(join(ctx.pacerHome, "strategy.yaml"), `
planner: claude-code
providers:
  claude-code: {usage: quota}
`);
  const expected = await statusLine(ctx, "{}");
  writeFileSync(join(ctx.pacerHome, "usage"), "blocks ledger directory creation");
  const stdin = JSON.stringify({ rate_limits: { seven_day: { used_percentage: 40 } } });
  expect(() => captureClaudeRateLimits(ctx, stdin)).toThrow();
  expect(await statusLine(ctx, stdin)).toBe(expected);
});
