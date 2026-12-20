#!/usr/bin/env bun
/**
 * Writes test/fixtures/m3-n6/consumers.json: what each TypeScript consumer of a bundled plugin does while
 * that plugin's row is switched off (`plugins.disabled`), for crates/acceptance/tests/bundled_consumers.rs.
 * Every scenario runs in a temporary HOME and PACER_HOME; nothing real is touched.
 *
 *   bun scripts/m3-n6a2-fixtures.ts
 */
import { chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { makeCtx } from "../src/ctx";
import { pluginRegistry } from "../src/plugins/index";
import { discoverEndpointModels } from "../src/plugins/endpoint-adapter";
import { agentSessionCapabilities } from "../src/plugins/agent-session";
import { pluginAvailabilityReason } from "../src/remote/eligibility";
import { replyProvider } from "../src/assistant/service";

const STRATEGY = "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\n";
const ROOT = join(import.meta.dir, "..");
const failure = async (run: () => unknown) => {
  try { return { ok: await run() ?? null }; }
  catch (error) { const e = error as { code?: string; message?: string }; return { error: { code: e.code ?? "internal", message: e.message ?? String(error) } }; }
};

async function scenario(disabled: string[]) {
  const dir = mkdtempSync(join(tmpdir(), "pacer-n6a2-"));
  const home = join(dir, "home"), pacerHome = join(dir, "ph");
  mkdirSync(home, { recursive: true }); mkdirSync(join(pacerHome, "plugins"), { recursive: true });
  chmodSync(join(pacerHome, "plugins"), 0o755);
  const sibling = join(home, "pacer-assistant-pacer");
  writeFileSync(sibling, "");
  writeFileSync(join(pacerHome, "strategy.yaml"), STRATEGY + (disabled.length ? `plugins:\n  disabled: [${disabled.join(", ")}]\n` : ""));
  const ctx = makeCtx({ home, pacerHome, env: { PATH: process.env.PATH ?? "/usr/bin:/bin", HOME: home, PACER_HOME: pacerHome, PACER_ASSISTANT_PACER_BIN: sibling } });
  const registry = pluginRegistry(ctx);
  const out = {
    // Only a row that is off is called: an enabled one would start its plugin process.
    ping: Object.fromEntries(await Promise.all(disabled.map(async id => [id, await failure(() => registry.call(ctx, id, "diagnostic.ping", {}))] as const))),
    endpointModels: await failure(() => discoverEndpointModels(ctx, { baseUrl: "http://127.0.0.1:9" })),
    agentSessionCapabilities: await failure(() => agentSessionCapabilities(ctx, { agent: "claude", version: "1.0.0" })),
    sshAvailability: pluginAvailabilityReason(ctx),
    replyProviderExecutor: replyProvider(ctx, "executor"),
    replyProviderPacer: replyProvider(ctx, "pacer"),
    notifiers: registry.findAll(ctx, "notifier"),
    states: Object.fromEntries(registry.list(ctx).filter(p => p.bundled).map(p => [p.id, p.state])),
  };
  await registry.shutdown();
  rmSync(dir, { recursive: true, force: true });
  return { disabled, ...out };
}

const out: Record<string, unknown> = { none: await scenario([]) };
for (const id of ["pacer-notify", "pacer-endpoints", "pacer-exec-direct", "pacer-exec-orca", "pacer-agent-session", "assistant-executor", "assistant-pacer", "pacer-ssh", "pacer-remote-caller", "pacer-dev"])
  out[id] = await scenario([id]);
mkdirSync(join(ROOT, "test/fixtures/m3-n6"), { recursive: true });
writeFileSync(join(ROOT, "test/fixtures/m3-n6/consumers.json"), JSON.stringify(out, null, 2) + "\n");
console.log(`wrote ${Object.keys(out).length} scenarios`);
process.exit(0);
