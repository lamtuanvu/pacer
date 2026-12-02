import { expect, test } from "bun:test";
import { existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { loadStrategy, validateStrategy } from "../src/config/strategy";
import { defaultHooks } from "../src/classify/hooks";
import { runTask } from "../src/tasks/runner";
import { computeStatus } from "../src/engine/status";
import { markBroken } from "../src/exec/broken";
import { cursorCliReason } from "../src/exec/cursor-cli";
import { runAttempt } from "../src/exec/direct";
import { createTask } from "../src/tasks/store";
import { fakeCtx, tmpDir, withLoginIndicators } from "./helpers";

const valid = "2026.11.30-6facbbb";
const reason = "cursor-agent is not the Cursor CLI (found: grok 2.0.6). Repoint it to Cursor.";
function fixture() {
  const bin = tmpDir(), path = join(bin, "cursor-agent"), calls = join(bin, "calls");
  const ctx = withLoginIndicators(fakeCtx({ which: n => n === "cursor-agent" ? path : "/usr/bin/true",
    env: { PATH: bin + ":/usr/bin:/bin" } }));
  const strategy = validateStrategy({planner:"claude-code", providers:{"claude-code":{}, cursor:{}, codex:{}},
    routing:[{default:["cursor","codex"]}]}, ctx.home);
  const install = (banner: string) => writeFileSync(path, `#!/bin/sh\necho "$1" >> '${calls}'\nprintf '%s\\n' '${banner}'\n`, {mode:0o755});
  return { ctx, strategy, path, calls, install };
}
test("ranking observes replacement and repair immediately, including in previews", async () => {
  const { ctx, strategy, install, calls } = fixture();
  const status = (cacheOnly = false, readOnly = false) => computeStatus({...ctx, readOnly}, strategy, {cacheOnly});
  install(valid);
  expect((await status()).providers.find(p=>p.id==="cursor")?.brokenReason).toBeUndefined();
  install("grok 2.0.6 (build details)");
  const preview = await status(false, true);
  expect(preview.executors.ranked.map(row=>row.id)).not.toContain("cursor");
  expect(preview.executors.ranked.map(row=>row.id)).toContain("codex");
  expect(preview.providers.find(p=>p.id==="cursor")?.brokenReason).toBe(reason);
  await status();
  const before = readFileSync(calls, "utf8");
  expect((await status(true,true)).providers.find(p=>p.id==="cursor")?.brokenReason).toBe(reason);
  expect(readFileSync(calls, "utf8")).toBe(before);
  install(valid);
  expect((await status()).executors.ranked.map(row=>row.id)).toContain("cursor");
  markBroken(ctx, "cursor", "separate startup failure");
  expect((await status()).providers.find(p=>p.id==="cursor")?.brokenReason).toBe("separate startup failure");
});
test("unknown version output never reaches the cache or mismatch reason", async () => {
  const { ctx, path, install } = fixture();
  install("secret diagnostic mentioning " + valid);
  expect(await cursorCliReason(ctx,path,ctx.env.PATH)).toBe(reason.replace("grok 2.0.6","unknown"));
  for (const file of readdirSync(join(ctx.pacerHome,"cache"))) {
    expect(readFileSync(join(ctx.pacerHome,"cache",file),"utf8")).not.toContain("secret diagnostic");
  }
});
for (const session of ["interactive","headless"] as const) test(`local ${session} refuses before task or create-chat argv`, async () => {
  const { ctx, strategy, install, calls } = fixture();
  install("grok 2.0.6");
  ctx.which = () => null; // Only the task environment finds this executable.
  const task = createTask(ctx,{brief:{goal:"check", repo:tmpDir()},kind:null,requestedExecutor:"cursor",timeoutS:10});
  const out = await runAttempt(ctx,{...strategy.providers.cursor,session},task);
  expect(out.attempt.brokenReason).toBe(reason);
  expect(readFileSync(calls,"utf8")).toBe("--version\n");
  expect(existsSync(join(ctx.pacerHome,"broken.json"))).toBe(false);
});

test("a swapped CLI after selection settles one bundled direct attempt", async () => {
  const { ctx, install, calls } = fixture();
  const repo = tmpDir();
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders: {claude-code: {}, cursor: {}}\nrouting: [{default: [cursor]}]\nexecution: {worktree: current, launch_mode: headless}\n");
  install(valid);
  const selected = await computeStatus(ctx, loadStrategy(ctx));
  install("grok 2.0.6");
  const task = createTask(ctx, {brief: {goal:"check",repo}, requestedExecutor:"cursor", kind:null,
    placement:{requested:"current"}, timeoutS:10});
  const result = await runTask(ctx,task.id,{
    loadStrategy, computeStatus:async()=>selected,
    hooks:{...defaultHooks, taskKind:async()=>"research"}, verifyRepo:async()=>({files:""}),
  });
  expect(result.result?.report).toContain(reason);
  expect(result.state).toBe("failed");
  expect(result.attempts).toHaveLength(1);
  expect(readFileSync(calls,"utf8").trim().split("\n")).toEqual(["--version","--version"]);
});

test("a hanging version probe returns a bounded verification failure", async () => {
  const { ctx, path } = fixture();
  writeFileSync(path, "#!/bin/sh\nexec /bin/sleep 30\n", {mode:0o755});
  expect(await cursorCliReason(ctx, path, ctx.env.PATH)).toBe("Could not verify the Cursor CLI with cursor-agent --version.");
}, 6000);
