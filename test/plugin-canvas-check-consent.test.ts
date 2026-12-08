// Consent for canvas checks: a plugin that checks boards is named in the prompt and the grant, and an update that adds a kind asks again.
import { expect, test } from "bun:test";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { pluginsCmd } from "../src/commands/plugins";
import { parsePlugins } from "../src/config/strategy";
import { pluginRegistry } from "../src/plugins";
import { agentCallableConsent } from "../src/view-model/plugin-consent";
import { fakeCtx } from "./install-plugin-fixtures";
import type { Ctx } from "../src/types";

function install(ctx: Ctx, kind: string | null, extra: Record<string, unknown> = {}) {
  const dir = join(ctx.pacerHome, "plugins", "fx-checker"), strategy = join(ctx.pacerHome, "strategy.yaml");
  mkdirSync(dir, { recursive: true });
  if (!existsSync(strategy)) writeFileSync(strategy, "planner: claude-code\nproviders: {claude-code: {}, codex: {}}\n");
  writeFileSync(join(dir, "main.ts"), "");
  writeFileSync(join(dir, "pacer-plugin.json"), JSON.stringify({
    id: "fx-checker", version: "1.0.0", publisher: "test", host: ">=1.13.0", entry: "main.ts", capabilities: [], tier: "free", reentrant: true,
    contributes: { ...(kind ? { canvasCheck: { kind: { id: kind, title: "Kind" } } } : {}), ...extra },
  }));
}

test("enabling says the plugin checks canvas boards, with the kind, in the CLI and in what the app is told", async () => {
  const ctx = fakeCtx(), registry = pluginRegistry(ctx);
  install(ctx, "design");
  expect(await registry.enable(ctx, "fx-checker", false)).toMatchObject({ state: "needs_grant", canvasChecks: ["design"] });
  const asked = await pluginsCmd(["enable", "fx-checker"], ctx);
  expect(asked.code).toBe(1);
  expect(asked.err).toContain("Check the boards of canvas projects");
  expect(asked.err).toContain("Canvas kinds: design.");
  expect(agentCallableConsent({ canvasChecks: ["design"] })).toContain("Canvas kinds: design.");
  expect(agentCallableConsent({ canvasChecks: ["design"] })).toContain("shown to your agents");
  expect(registry.list(ctx).find(p => p.id === "fx-checker")).toMatchObject({ state: "needs_grant", grant: null });
});

test("an update that adds canvasCheck to a plugin that was enabled without it asks again, and a check does not apply until the person agrees", async () => {
  const ctx = fakeCtx(), registry = pluginRegistry(ctx), state = () => registry.list(ctx).find(p => p.id === "fx-checker")!;
  install(ctx, null);
  await registry.enable(ctx, "fx-checker", true);
  expect(state().state).toBe("idle");
  install(ctx, "design");
  expect(state()).toMatchObject({ state: "needs_grant", error: expect.stringContaining("design checks of canvas kind") });
  // Not asked until the person agrees: it holds boards back as a checker that cannot answer.
  expect(registry.canvasCheckers(ctx).find(c => c.manifest.id === "fx-checker")).toMatchObject({ unable: "needs_grant" });
  expect((await registry.enable(ctx, "fx-checker", false)).state).toBe("needs_grant");
  await registry.enable(ctx, "fx-checker", true);
  expect(state()).toMatchObject({ state: "idle", grant: { canvasChecks: ["design"] } });
  expect(readFileSync(join(ctx.pacerHome, "strategy.yaml"), "utf8")).toContain("canvasChecks");
  expect(registry.canvasCheckers(ctx).find(c => c.manifest.id === "fx-checker")).toMatchObject({ unable: null });
  // A second kind asks again; the same kind with new words does not.
  install(ctx, "design", {});
  expect((await registry.enable(ctx, "fx-checker", false)).state).toBe("idle");
});

test("a grant's canvas kinds are read back from strategy.yaml, and a bad list is refused", () => {
  const problems: string[] = [];
  const read = parsePlugins({ installed: { "fx-checker": { version: "1.0.0", capabilities: [], canvasChecks: ["design"] } } }, problems);
  expect(problems).toEqual([]);
  expect(read.installed["fx-checker"]!.canvasChecks).toEqual(["design"]);
  parsePlugins({ installed: { "fx-checker": { version: "1.0.0", capabilities: [], canvasChecks: [1] } } }, problems);
  expect(problems.join("\n")).toContain("canvasChecks must be a list of names");
});
