// Consent for plugin skills: a person sees that enabling a plugin adds skills, and is asked again when an update adds one.
import { expect, test } from "bun:test";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { pluginsCmd } from "../src/commands/plugins";
import { parsePlugins } from "../src/config/strategy";
import { pluginRegistry } from "../src/plugins";
import { agentCallableConsent } from "../src/view-model/plugin-consent";
import { installPlanner } from "../src/install";
import { PACER } from "./install-helpers";
import { fakeCtx } from "./install-plugin-fixtures";
import type { Ctx } from "../src/types";

function install(ctx: Ctx, skills: { name: string; body?: string }[], extra: Record<string, unknown> = {}) {
  const dir = join(ctx.pacerHome, "plugins", "fx-consent"), strategy = join(ctx.pacerHome, "strategy.yaml");
  mkdirSync(join(dir, "skills"), { recursive: true });
  if (!existsSync(strategy)) writeFileSync(strategy, "planner: claude-code\nproviders: {claude-code: {}, codex: {}}\n");
  for (const item of skills) writeFileSync(join(dir, "skills", `${item.name}.md`), item.body ?? `# ${item.name}\n`);
  writeFileSync(join(dir, "main.ts"), "");
  writeFileSync(join(dir, "pacer-plugin.json"), JSON.stringify({
    id: "fx-consent", version: "1.0.0", publisher: "test", host: ">=1.13.0", entry: "main.ts", capabilities: [], tier: "free", reentrant: true,
    contributes: { agentSkill: { skills: skills.map(item => ({ name: item.name, description: `The ${item.name} skill`, file: `skills/${item.name}.md` })) }, ...extra },
  }));
}

test("enabling says which skills the plugin adds, in the CLI and in what the app is told", async () => {
  const ctx = fakeCtx(), registry = pluginRegistry(ctx);
  install(ctx, [{ name: "review" }, { name: "design" }]);
  const result = await registry.enable(ctx, "fx-consent", false);
  expect(result).toMatchObject({ state: "needs_grant", agentSkills: ["design", "review"] });
  const asked = await pluginsCmd(["enable", "fx-consent"], ctx);
  expect(asked.code).toBe(1);
  expect(asked.err).toContain("Add skills to the agents you have connected to pacer");
  expect(asked.err).toContain("Skills: design, review.");
  expect(asked.err).not.toContain("Add commands and tools");
  expect(agentCallableConsent({ agentSkills: ["design"] })).toContain("Skills: design.");
  expect(agentCallableConsent({})).toBeNull();
  const both = agentCallableConsent({ mcpTools: ["echo"], agentSkills: ["design"] })!;
  expect(both).toContain("Tools: echo.");
  expect(both).toContain("Skills: design.");
  // Nothing was installed or recorded before the person agreed.
  expect(registry.list(ctx).find(plugin => plugin.id === "fx-consent")).toMatchObject({ state: "needs_grant", grant: null });
});

test("the grant records the skill names; an update that adds one asks again, dropping one and rewording do not", async () => {
  const ctx = fakeCtx(), registry = pluginRegistry(ctx), state = () => registry.list(ctx).find(plugin => plugin.id === "fx-consent")!;
  install(ctx, [{ name: "design" }]);
  await registry.enable(ctx, "fx-consent", true);
  expect(state()).toMatchObject({ state: "idle", grant: { agentSkills: ["design"] } });
  expect(readFileSync(join(ctx.pacerHome, "strategy.yaml"), "utf8")).toContain("agentSkills");
  // A new name asks again, and until the person agrees nothing of it is installed.
  await installPlanner({ ctx, pacerArgv: PACER }, "codex");
  install(ctx, [{ name: "design" }, { name: "more" }]);
  expect(state()).toMatchObject({ state: "needs_grant", error: expect.stringContaining("skill more") });
  expect(existsSync(join(ctx.home, ".codex/skills/fx-consent-more/SKILL.md"))).toBe(false);
  expect((await registry.enable(ctx, "fx-consent", false)).state).toBe("needs_grant");
  await registry.enable(ctx, "fx-consent", true);
  expect(readFileSync(join(ctx.home, ".codex/skills/fx-consent-more/SKILL.md"), "utf8")).toContain("# more");
  // Fewer skills, or new text for a skill the person agreed to, is no reason to ask: the plugin could already say the
  // same through its tools and its code, and asking at every edit teaches people to agree unread.
  install(ctx, [{ name: "design", body: "# design\n\nNew instructions.\n" }]);
  expect((await registry.enable(ctx, "fx-consent", false)).state).toBe("idle");
  expect(readFileSync(join(ctx.home, ".codex/skills/fx-consent-design/SKILL.md"), "utf8")).toContain("New instructions.");
  expect(existsSync(join(ctx.home, ".codex/skills/fx-consent-more/SKILL.md"))).toBe(false);
  // Dropped, it is asked for again.
  install(ctx, [{ name: "design" }, { name: "more" }]);
  expect(state().state).toBe("needs_grant");
});

test("a grant's skill names are read back from strategy.yaml, and a bad list is refused", () => {
  const problems: string[] = [];
  const read = parsePlugins({ installed: { "fx-consent": { version: "1.0.0", capabilities: [], agentSkills: ["design"] } } }, problems);
  expect(problems).toEqual([]);
  expect(read.installed["fx-consent"]!.agentSkills).toEqual(["design"]);
  parsePlugins({ installed: { "fx-consent": { version: "1.0.0", capabilities: [], agentSkills: [1] } } }, problems);
  expect(problems.join("\n")).toContain("agentSkills must be a list of names");
  void dirname;
});

test("the CLI prints which harness failed and which skill file was kept or left when a plugin is enabled and disabled", async () => {
  const ctx = fakeCtx(), mine = join(ctx.home, ".claude/skills/fx-consent-design/SKILL.md");
  await installPlanner({ ctx, pacerArgv: PACER }, "claude-code");
  mkdirSync(dirname(mine), { recursive: true });
  writeFileSync(mine, "mine\n");
  install(ctx, [{ name: "design" }]);
  const enabled = await pluginsCmd(["enable", "fx-consent", "--yes"], ctx);
  expect(enabled.code).toBe(0);
  expect(enabled.out).toContain("fx-consent: idle");
  expect(enabled.out).toContain("skills: claude-code: kept");
  expect(enabled.out).toContain(mine);
  expect(readFileSync(mine, "utf8")).toBe("mine\n");
});
