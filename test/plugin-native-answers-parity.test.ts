import { expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { answerCapability } from "../src/plugins/host";
import { manifestSchema } from "../src/plugins/protocol";
import { fakeCtx } from "./helpers";

const driver = join(import.meta.dir, "..", "target", "debug", "examples", "registry_diff");
const rust = (input: object) =>
  JSON.parse(spawnSync(driver, [], { input: `${JSON.stringify(input)}\n` }).stdout.toString());

const base = (ctx: ReturnType<typeof fakeCtx>) => ({
  home: ctx.home,
  pacerHome: ctx.pacerHome,
  env: ctx.env,
});

/** Plan B0c-4 secrets cases use the legacy assistant id (Rust `ASSISTANT_LEGACY`). */
const ASSISTANT_ID = "pacer-assistant";

const assistantManifest = manifestSchema.parse({
  id: ASSISTANT_ID,
  version: "1.0.0",
  publisher: "t",
  host: ">=1.11.0",
  entry: "main.js",
  capabilities: [{ name: "secrets.resolve" }],
  contributes: { assistant: { reply: true, backend: "pacer" } },
});

const signManifest = manifestSchema.parse({
  id: "demo",
  version: "1.0.0",
  publisher: "t",
  host: ">=1.4.0",
  entry: "main.js",
  capabilities: [{ name: "identity.sign", scopes: ["conformance"] }],
  contributes: {},
});

function seedAssistantAccount(ctx: ReturnType<typeof fakeCtx>, account: string, key: string, source: string) {
  mkdirSync(join(ctx.pacerHome, "secrets"), { recursive: true });
  writeFileSync(join(ctx.pacerHome, "secrets", `${account}.key`), key);
  writeFileSync(
    join(ctx.pacerHome, "strategy.yaml"),
    `planner: claude-code
accounts:
  claude-code: {kind: claude}
  ${account}: {kind: endpoint, usage: unmetered, connection: {api: openai-compatible, base_url: "http://127.0.0.1:9/v1", key: ${source}, models: [{id: m, context: 100, output: 10, tools: false}]}}
runners:
  opencode#${account}: {model: m}
`,
  );
}

test("secrets.resolve parity for the assistant account file key", async () => {
  const ctx = fakeCtx();
  seedAssistantAccount(ctx, "e1", "k", "file");
  const { readSettings, writeSettings } = await import("../src/assistant/store");
  const current = readSettings(ctx);
  writeSettings(ctx, {
    runner: current.runner,
    account: "e1",
    backend: current.backend,
    expect_rev: current.rev,
  });
  const params = { ref: "endpoint:e1" };
  const ts = await answerCapability(ctx, { id: ASSISTANT_ID, manifest: assistantManifest }, "capability.secrets.resolve", params);
  const rs = rust({
    op: "answer",
    id: ASSISTANT_ID,
    method: "capability.secrets.resolve",
    params,
    manifest: assistantManifest,
    coreMethods: ["capability.secrets.resolve"],
    ...base(ctx),
  });
  expect(rs.result).toEqual(ts);
});

test("identity.sign refusal parity for an undeclared purpose", async () => {
  const ctx = fakeCtx();
  const params = { purpose: "missing-scope", payload: "eA==" };
  await expect(
    answerCapability(ctx, { id: "demo", manifest: signManifest }, "capability.identity.sign", params),
  ).rejects.toMatchObject({ code: "capability_denied" });
  const rs = rust({
    op: "answer",
    id: "demo",
    method: "capability.identity.sign",
    params,
    manifest: signManifest,
    coreMethods: ["capability.identity.sign"],
    ...base(ctx),
  });
  expect(rs.error?.data?.code).toBe("capability_denied");
});
