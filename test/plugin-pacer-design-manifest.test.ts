// The bundled pacer-design plugin's scaffold: off in a fresh home, the one place the design kind is named, and the
// canvas.projects capability's manifest rules.
import { expect, test } from "bun:test";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join, relative } from "node:path";
import { BUNDLED } from "../plugins/bundled";
import { DESIGN_KIND, DESIGN_TOOLS, manifest } from "../plugins/pacer-design/manifest";
import { pluginRegistry } from "../src/plugins";
import { manifestSchema } from "../src/plugins/protocol";
import { listedPluginTools } from "../src/plugins/tool-call";
import { plannerToolPlugins } from "../src/plugins/tool-consent";
import { fakeCtx } from "./install-plugin-fixtures";

test("a fresh home lists pacer-design as bundled and disabled, with no tools listed and no skill installed", () => {
  const ctx = fakeCtx();
  const plugin = pluginRegistry(ctx).list(ctx).find(p => p.id === "pacer-design");
  expect(plugin).toMatchObject({ bundled: true, enabled: false, state: "disabled", grant: null });
  expect(plannerToolPlugins(ctx).has("pacer-design")).toBe(false);
  for (const session of ["planner", "executor", "user"] as const) expect(listedPluginTools(ctx, session).filter(tool => tool.plugin === "pacer-design")).toEqual([]);
  // No harness folder was touched.
  expect(existsSync(join(ctx.home, ".claude"))).toBe(false);
  expect(existsSync(join(ctx.pacerHome, "plugin-tools.json"))).toBe(false);
});

test("the manifest declares the design kind, the six tools and commands, one skill and the canvas.projects capability", () => {
  const parsed = manifestSchema.parse(manifest);
  expect(parsed.contributes.canvasCheck).toEqual({ kind: DESIGN_KIND });
  expect(DESIGN_KIND).toEqual({ id: "design", title: "Design", startWorkflow: "pacer-design/design", startVariants: { 1: "pacer-design/design-single", 2: "pacer-design/design", 3: "pacer-design/design-three" }, handoffTool: "handoff" });
  const names: string[] = ["system-read", "system-init", "check", "handoff", "verify", "critique-rubric"];
  expect(parsed.contributes.mcpTools!.map(tool => tool.name)).toEqual(names);
  expect(parsed.contributes.commands!.map(command => command.name)).toEqual(names);
  expect(DESIGN_TOOLS.map(tool => tool.name as string)).toEqual(names);
  expect(parsed.contributes.agentSkill!.skills.map(skill => skill.name)).toEqual(["pacer-design"]);
  expect(parsed.capabilities.map(capability => capability.name)).toEqual(["fs.tree", "canvas.projects"]);
  expect(parsed.host).toBe(">=1.13.0");
  const bundled = BUNDLED.find(plugin => plugin.manifest.id === "pacer-design")!;
  expect(bundled.offByDefault).toBe(true);
  expect(bundled.files?.["skill/design.md"]).toContain("pacer canvas");
});

test("canvas.projects needs host 1.13.0 and fs.tree; the capability is part of the protocol", () => {
  const base = { id: "fx-projects", version: "1.0.0", publisher: "test", entry: "main.ts", contributes: {}, reentrant: true, tier: "free" };
  const parse = (over: object) => manifestSchema.safeParse({ ...base, host: ">=1.13.0", capabilities: [{ name: "fs.tree" }, { name: "canvas.projects" }], ...over });
  expect(parse({}).success).toBe(true);
  expect(parse({ host: ">=1.12.0" }).success).toBe(false);
  expect(parse({ capabilities: [{ name: "canvas.projects" }] }).success).toBe(false);
});

test("the core names no canvas kind: `design` appears in code only in the plugin", () => {
  const root = join(import.meta.dir, "..");
  const found: string[] = [];
  const walk = (dir: string) => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const path = join(dir, entry.name);
      if (entry.isDirectory()) { if (entry.name !== "node_modules") walk(path); continue; }
      if (!/\.tsx?$/.test(entry.name) || entry.name === "assets.generated.ts") continue;
      if (/["'`]design["'`]/.test(readFileSync(path, "utf8"))) found.push(relative(root, path));
    }
  };
  walk(join(root, "src"));
  expect(found).toEqual([]);
});
