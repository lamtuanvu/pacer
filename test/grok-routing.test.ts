import { expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { validateStrategy } from "../src/config/strategy";
import { computeStatus } from "../src/engine/status";
import { accountEvidenceScope } from "../src/evidence/scope";
import { markAuthFailed } from "../src/usage/auth";
import { markExhausted } from "../src/usage/reactive";
import { detect, starterStrategy } from "../src/install/init";
import { fakeCtx, withLoginIndicators } from "./helpers";

function installation() {
  const base = withLoginIndicators(fakeCtx());
  const path = join(base.home, "agents");
  mkdirSync(path);
  const ctx = { ...base, env: { HOME: base.home, PATH: path }, which: (name: string) => Bun.which(name, { PATH: path }) };
  const install = (bin: string, banner: string) => writeFileSync(join(path, bin), `#!/bin/sh
case "$1" in
  --version) echo '${banner}';;
  --help) echo '  whoami  Show account status';;
  whoami) echo '{"isAuthenticated":true,"status":"authenticated"}';;
  *) exit 2;;
esac
`, { mode: 0o700 });
  install("cursor-agent", "2026.11.30-6facbbb");
  install("grok", "grok 2.0.7 (0123456789ab, public 1.0.98) [unified]");
  const strategy = validateStrategy({ planner: "codex", accounts: { codex: {kind:"codex"}, legacy: {kind:"cursor"}, build: {kind:"grok"} },
    routing: [{default:["cursor", "grok"]}] }, "strategy.yaml");
  const status = () => computeStatus(ctx, strategy, {servicePath:true, profile:null});
  return { ctx, install, strategy, status };
}

test("limits exclude only the default account that received the limit", async () => {
  for (const [limited, other] of [["cursor", "grok"], ["grok", "cursor"]]) {
    const {ctx, strategy, status} = installation();
    expect((await status()).executors.ranked.map(r => r.id)).toEqual(["cursor", "grok"]);
    markExhausted(ctx, strategy.runners[limited].account, ctx.now + 3600, { manual: true });
    expect((await status()).executors.ranked.map(r => r.id)).toEqual([other]);
  }
});

test("a newer scoped authentication failure wins until a new Grok sign-in observation", async () => {
  const {ctx, status, strategy} = installation();
  await status();
  const scope = {...accountEvidenceScope(strategy.accounts.build), runner: "grok", model:"default", host:"local"};
  ctx.now += 1;
  markAuthFailed(ctx, "build", "401 unauthorized", {attempt: true, scope});
  expect((await status()).executors.ranked.map(r => r.id)).toEqual(["cursor"]);
  ctx.now += 61;
  expect((await status()).executors.ranked.map(r => r.id)).toEqual(["cursor", "grok"]);
});

test("setup keeps one account for migrated aliases and both accounts when a legacy CLI is available", async () => {
  const {ctx, install} = installation();
  install("cursor-agent", "grok 2.0.7");
  const initial = starterStrategy(await detect(ctx), "codex");
  expect(initial).toContain("  cursor: {usage: reactive");
  expect(initial).not.toContain("  grok:");
  install("agent", "2026.11.30-6facbbb");
  const split = starterStrategy(await detect(ctx), "codex");
  expect(split).toContain("  cursor: {usage: reactive");
  expect(split).toContain("  grok: {usage: reactive");
});
