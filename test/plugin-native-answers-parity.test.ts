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

const manifest = manifestSchema.parse({
  id: "pacer-assistant",
  version: "1.0.0",
  publisher: "pacer",
  host: ">=1.11.0",
  entry: "main.ts",
  capabilities: [{ name: "secrets.resolve" }, { name: "identity.sign", scopes: ["conformance"] }],
  contributes: { assistant: { reply: true, backend: "pacer" } },
});

function seedSecretsHome(ctx: ReturnType<typeof fakeCtx>, account: string, key: string, source: string) {
  mkdirSync(join(ctx.pacerHome, "secrets"), { recursive: true });
  writeFileSync(join(ctx.pacerHome, "secrets", `${account}.key`), key);
  writeFileSync(
    join(ctx.pacerHome, "strategy.yaml"),
    `name: work\naccounts:\n  ${account}:\n    connection:\n      key: ${source}\n`,
  );
}

test("secrets.resolve parity for the assistant account file key", async () => {
  const ctx = fakeCtx();
  seedSecretsHome(ctx, "e1", "k", "file");
  const { assistantDatabase, readSettings, writeSettings } = await import("../src/assistant/store");
  const db = assistantDatabase(ctx);
  const current = readSettings(ctx);
  writeSettings(ctx, { ...current, account: "e1", rev: current.rev });
  const params = { ref: "endpoint:e1" };
  const ts = await answerCapability(ctx, { id: "pacer-assistant", manifest }, "capability.secrets.resolve", params);
  const rs = rust({
    op: "answer",
    id: "pacer-assistant",
    method: "capability.secrets.resolve",
    params,
    manifest,
    coreMethods: ["capability.secrets.resolve"],
    ...base(ctx),
  });
  expect(rs.result).toEqual(ts);
});

test("identity.sign refusal parity for an undeclared purpose", async () => {
  const ctx = fakeCtx();
  const params = { purpose: "missing-scope", payload: "eA==" };
  await expect(
    answerCapability(ctx, { id: "demo", manifest }, "capability.identity.sign", params),
  ).rejects.toMatchObject({ code: "capability_denied" });
  const rs = rust({
    op: "answer",
    id: "demo",
    method: "capability.identity.sign",
    params,
    manifest,
    coreMethods: ["capability.identity.sign"],
    ...base(ctx),
  });
  expect(rs.error?.data?.code).toBe("capability_denied");
});