import { expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fakeCtx } from "./helpers";
function accountCtx() {
 const ctx = fakeCtx(); mkdirSync(ctx.pacerHome, {recursive: true});
 writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "accounts:\n  personal: {kind: claude}\n  work: {kind: claude, home: ~/.work-agent}\nplanner: claude-code#work\nrouting:\n  - default: [claude-code]\n"); return ctx;
}
import { statusLine } from "../src/install/statusline";

async function fixture() {
  const ctx = accountCtx();
  mkdirSync(join(ctx.pacerHome, "cache"), { recursive: true });
  for (const [file, used] of [["claude-rate-limits.json", 10], ["claude-rate-limits.work.json", 99]] as const)
    writeFileSync(join(ctx.pacerHome, "cache", file), JSON.stringify({ seven_day: {used_percentage: used, resets_at: ctx.now + 86400}, captured_at: ctx.now }));
  return ctx;
}


test("status line uses the account the session actually runs on", async () => {
  const ctx = await fixture(); ctx.env.CLAUDE_CONFIG_DIR = join(ctx.home, ".claude");
  const line = await statusLine(ctx, "{}");
  expect(line).toContain("relaxed");
});


