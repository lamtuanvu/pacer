import { expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { validateStrategy } from "../src/config/strategy";
import { starterStrategy, detect } from "../src/install/init";
import { computeStatus } from "../src/engine/status";
import { decideGuard } from "../src/guard/guard";
import { defaultHooks } from "../src/classify/hooks";
import { renderText } from "../src/render/text";
import { loginIndicator } from "../src/install/login";
import { plannerPreview } from "../src/plugins/planner-preview";
import { agentPlans } from "../src/install/detection";
import { fakeCtx } from "./helpers";
import { closedPort } from "./pinned-port";



test("UNKNOWN planner usage is honest and guard observes even a classifier denial", async () => {
  const ctx = fakeCtx({ env: { OLLAMA_HOST: `127.0.0.1:${closedPort()}` } });
  const s = validateStrategy(Bun.YAML.parse(starterStrategy(await detect(ctx))), "test");
  const st = await computeStatus(ctx, s);
  st.executors.ranked = [{ id: "codex", score: 1, verdict: "UNKNOWN", reason: "unknown" }];
  const text = renderText(st);
  expect(text).toContain("usage not measured yet (waiting for the first status-line update)");
  expect(text).not.toContain("is on pace");
  expect((await decideGuard(ctx, { subagentType: "general-purpose", prompt: "Implement" }, {
    status: async () => st,
    hooks: { ...defaultHooks, guard: async () => ({ allow: false, adapter: "test", confidence: 1 }) },
  })).allow).toBe(true);
});

test("signed-out executors are excluded without subprocess login probes", async () => {
  const ctx = fakeCtx({ which: bin => ["claude", "codex", "agy"].includes(bin) ? `/fixture/${bin}` : null });
  const s = validateStrategy(Bun.YAML.parse(starterStrategy(await detect(ctx))), "test");
  ctx.run = async () => { throw Error("no subprocess allowed"); };
  expect((await computeStatus(ctx, s)).executors.excluded).toContainEqual(expect.objectContaining({ id: "codex", account: "codex", reason: "signed out — run codex login" }));
  mkdirSync(join(ctx.home, ".codex"), { recursive: true });
  writeFileSync(join(ctx.home, ".codex/auth.json"), "{}");
  const st = await computeStatus(ctx, s);
  expect(st.executors.ranked.map(e => e.id)).toContain("codex");
  expect(st.executors.ranked.map(e => e.id)).toContain("agy");
});



test("Claude preview discloses new status line or preserves existing status line with pipe advice", async () => {
  const ctx = fakeCtx({ which: bin => bin === "claude" ? "/fixture/claude" : null });
  const preview = async () => (await plannerPreview(ctx,"claude-code",join(ctx.home,".claude"))).detail!;
  expect(await preview()).toContain("SessionStart + PreToolUse hooks, and the status line (pacer statusline) because none is set");
  mkdirSync(join(ctx.home, ".claude"), { recursive: true });
  writeFileSync(join(ctx.home, ".claude/settings.json"), JSON.stringify({ statusLine: { command: "custom-status" } }));
  expect(await preview()).toContain("existing status line will be left alone");
  expect(await preview()).toContain("pacer statusline");
});


test("OpenCode-only starter migrates without inventing a budget account or executor", async () => {
  const ctx = fakeCtx({ which: bin => bin === "opencode" ? "/fixture/opencode" : null });
  const strategy = validateStrategy(Bun.YAML.parse(starterStrategy(await detect(ctx))), "test");
  expect(Object.keys(strategy.providers)).toEqual([]);
  expect((await computeStatus(ctx, strategy)).executors.ranked).toEqual([]);
});

test("login indicators respect config folders and uncheckable providers", () => {
  const ctx = fakeCtx({ env: { CODEX_HOME: "/nonexistent-config" } });
  const folder = join(ctx.home, "codex-work");
  mkdirSync(folder);
  writeFileSync(join(folder, "auth.json"), "{}");
  expect(loginIndicator(ctx, "codex")?.loggedIn).toBe(false);
  expect(loginIndicator(ctx, "codex", folder)?.loggedIn).toBe(true);
  ctx.env.CODEX_HOME = folder;
  expect(loginIndicator(ctx, "codex")?.loggedIn).toBe(true);
  expect(loginIndicator(ctx, "agy")).toBeNull();
});

test("remote runners are not excluded by missing local login indicators", async () => {
  const ctx = fakeCtx({ which: bin => bin === "claude" || bin === "codex" ? `/fixture/${bin}` : null });
  const strategy = validateStrategy(Bun.YAML.parse(starterStrategy(await detect(ctx))), "test");
  strategy.runners.codex.host = "remote";
  expect((await computeStatus(ctx, strategy)).executors.ranked.map(e => e.id)).toContain("codex");
});

test("malformed Claude settings do not break read-only agent discovery", async () => {
  const ctx = fakeCtx({ which: bin => bin === "claude" ? "/fixture/claude" : null });
  mkdirSync(join(ctx.home, ".claude"), { recursive: true });
  writeFileSync(join(ctx.home, ".claude/settings.json"), "{broken");
  expect(agentPlans(ctx.home, ctx.pacerHome, ctx.which)).toHaveLength(1);
  expect((await plannerPreview(ctx,"claude-code",join(ctx.home,".claude"))).detail).toContain("cannot preview malformed settings");
});
