import { expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { main } from "../src/cli";
import { fakeCtx } from "./helpers";
function accountCtx() {
 const ctx = fakeCtx(); mkdirSync(ctx.pacerHome, {recursive: true});
 writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "accounts:\n  personal: {kind: claude}\n  work: {kind: claude, home: ~/.work-agent}\nplanner: claude-code#work\nrouting:\n  - default: [claude-code]\n"); return ctx;
}
import { statusLine } from "../src/install/statusline";
import { loadStrategy } from "../src/config/strategy";
import { fileClaudeReading } from "./usage-ledger-fixtures";

async function fixture() {
  const ctx = accountCtx();
  const accounts = loadStrategy(ctx).accounts;
  for (const [name, used] of [["personal", 10], ["work", 99]] as const)
    fileClaudeReading(ctx, { seven_day: {used_percentage: used, resets_at: ctx.now + 86400} }, accounts[name]);
  return ctx;
}
test("hook resolves the actual planner account from its environment", async () => {
  const ctx = await fixture();
  const path = join(ctx.pacerHome, "strategy.yaml");
  writeFileSync(path, (await Bun.file(path).text()).replace("planner: claude-code#work", "planner: claude-code"));
  ctx.env.CLAUDE_CONFIG_DIR = join(ctx.home, ".work-agent");
  const r = await main(["status", "--hook", "claude-code"], ctx);
  expect(r.code).toBe(0); expect(r.out).toContain("Mode: EMERGENCY"); expect(r.out).toContain("Claude Code (work)'s quota");
});
test("hook unknown folder falls back to default budget with visible structured warning", async () => {
  const ctx = await fixture(); ctx.env.CLAUDE_CONFIG_DIR = join(ctx.home, "unknown");
  const r = await main(["status", "--hook", "claude-code"], ctx);
  expect(r.out).toContain("Claude may do small and medium edits");
  expect(r.out).toContain("Mode: RELAXED");
  expect(JSON.parse(r.out).warnings).toEqual(["planner session runs on an unknown config folder"]);
});
test("a session in an unlisted folder is the account signed in to the same login", async () => {
  const ctx = await fixture();
  const login = JSON.stringify({ oauthAccount: { accountUuid: "acct-work", organizationUuid: "org-work" } });
  mkdirSync(join(ctx.home, ".work-agent"), { recursive: true });
  writeFileSync(join(ctx.home, ".work-agent", ".claude.json"), login);
  // Signing in changes the work account's owner, so its reading is filed again under the login.
  fileClaudeReading(ctx, { seven_day: {used_percentage: 99, resets_at: ctx.now + 86400} }, loadStrategy(ctx).accounts.work);
  const elsewhere = join(ctx.home, "profiles", "p1");
  mkdirSync(elsewhere, { recursive: true });
  writeFileSync(join(elsewhere, ".claude.json"), login);
  ctx.env.CLAUDE_CONFIG_DIR = elsewhere;
  const r = await main(["status", "--hook", "claude-code"], ctx);
  expect(r.out).toContain("Claude Code (work)'s quota");
  expect(JSON.parse(r.out).warnings ?? []).toEqual([]);
  // A folder on a login no account has still falls back to the default budget, with the warning.
  writeFileSync(join(elsewhere, ".claude.json"), JSON.stringify({ oauthAccount: { accountUuid: "acct-x", organizationUuid: "org-x" } }));
  expect(JSON.parse((await main(["status", "--hook", "claude-code"], ctx)).out).warnings).toEqual(["planner session runs on an unknown config folder"]);
});

test("status line uses the account the session actually runs on", async () => {
  const ctx = await fixture(); ctx.env.CLAUDE_CONFIG_DIR = join(ctx.home, ".claude");
  const line = await statusLine(ctx, "{}");
  expect(line).toContain("relaxed");
});

test("Codex hooks select CODEX_HOME and warn when it is unknown", async () => {
  const ctx = fakeCtx(); mkdirSync(ctx.pacerHome, {recursive: true});
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "accounts:\n  personal: {kind: codex}\n  work: {kind: codex, home: ~/.work-agent}\nplanner: codex#work\nrouting:\n  - default: [codex]\n");
  for (const [folder, used] of [[".codex", 10], [".work-agent", 99]] as const) {
    mkdirSync(join(ctx.home, folder, "sessions"), {recursive: true});
    writeFileSync(join(ctx.home, folder, "sessions/rollout-test.jsonl"), JSON.stringify({timestamp: new Date(ctx.now*1000).toISOString(), rate_limits: {primary: {used_percent: used, window_minutes: 10080, resets_at: ctx.now + 86400}}})+"\n");
  }
  ctx.env.CODEX_HOME = join(ctx.home, ".work-agent");
  expect((await main(["status", "--hook", "codex"], ctx)).out).toContain("Mode: EMERGENCY");
  ctx.env.CODEX_HOME = join(ctx.home, "unknown");
  const r = await main(["status", "--hook", "codex"], ctx);
  expect(r.out).toContain("Mode: RELAXED");
  expect(r.out).toContain("Warning: planner session runs on an unknown config folder");
});
