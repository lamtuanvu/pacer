// A plugin turned on in another process (a terminal's `pacer canvas enable`, whose own workflow sync ends with it): the
// service's registry sees the change at its next refresh and syncs the plugin's workflows itself, once.
import { afterEach, expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { BUNDLED } from "../plugins/bundled";
import { bundledPluginSpawn, pluginRegistry, shutdownPlugins } from "../src/plugins";
import { PluginRegistry } from "../src/plugins/registry";
import { getDefinition } from "../src/workflow/store";
import type { Ctx } from "../src/types";
import { fakeCtx } from "./install-plugin-fixtures";

const homes: Ctx[] = [];
afterEach(async () => { await Promise.all(homes.splice(0).map(ctx => shutdownPlugins(ctx))); });

test("the service registry syncs a plugin's workflows when another process turned the plugin on", async () => {
  const ctx = fakeCtx();
  homes.push(ctx);
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders: {claude-code: {}}\n");
  // The service's registry has read pacer-design while it was off.
  const service = pluginRegistry(ctx);
  expect(service.list(ctx).find(p => p.id === "pacer-design")?.state).toBe("disabled");
  // Another process turns it on and exits before its own sync runs (its sync is marked as already under way).
  const other = new PluginRegistry({ bundled: BUNDLED, spawnBundled: bundledPluginSpawn });
  (other as unknown as { workflowSyncs: Set<string> }).workflowSyncs.add("pacer-design");
  await other.enable(ctx, "pacer-design", true);
  await Bun.sleep(200);
  expect(getDefinition(ctx, "pacer-design/design")).toBeNull();
  // The service's next read sees the plugin on and syncs its workflows.
  expect(service.list(ctx).find(p => p.id === "pacer-design")?.enabled).toBe(true);
  const end = Date.now() + 15_000;
  while (!getDefinition(ctx, "pacer-design/design") && Date.now() < end) await Bun.sleep(50);
  expect(getDefinition(ctx, "pacer-design/design")?.id).toBe("pacer-design/design");
  await shutdownPlugins({ pacerHome: ctx.pacerHome });
}, 30_000);
