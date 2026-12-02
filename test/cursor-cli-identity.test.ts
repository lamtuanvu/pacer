import { expect, test } from "bun:test";
import { existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { loadStrategy, validateStrategy } from "../src/config/strategy";
import { defaultHooks } from "../src/classify/hooks";
import { runTask } from "../src/tasks/runner";
import { computeStatus } from "../src/engine/status";
import { markBroken } from "../src/exec/broken";
import { cursorCliReason } from "../src/exec/cursor-cli";
import { terminalEnv } from "../src/exec/login-env";
import { runAttempt } from "../src/exec/direct";
import { createTask } from "../src/tasks/store";
import { fakeCtx, fakeLoginShell, gitRepo, realRun, tmpDir, withLoginIndicators } from "./helpers";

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
  const cold = await status(true, true);
  expect(cold.providers.find(p=>p.id==="cursor")?.brokenReason).toBe("Cursor CLI identity has not been verified.");
  expect(cold.executors.ranked.map(r=>r.id)).not.toContain("cursor");
  expect(existsSync(calls)).toBe(false);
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

test("routing and the bundled provider use the same login Cursor executable", async () => {
  const home = tmpDir(), service = tmpDir(), login = tmpDir(), repo = gitRepo();
  const serviceExe = join(service, "cursor-agent"), loginExe = join(login, "cursor-agent");
  const writeAgent = (path: string, version: string) => writeFileSync(path, `#!/bin/sh
echo "$1" >> '${path}.calls'
case "$1" in
  --version) echo '${version}';;
  create-chat) echo fixture-chat;;
  *) echo 'ran the login Cursor';;
esac
`, {mode:0o755});
  writeAgent(serviceExe, "grok 2.0.6");
  writeAgent(loginExe, valid);
  writeFileSync(join(service, "codex"), "#!/bin/sh\nexit 0\n", {mode:0o755});
  const env = {HOME: home, PATH: `${service}:${dirname(process.execPath)}:/usr/bin:/bin`,
    SHELL: fakeLoginShell(home, `export PATH='${login}':"$PATH"`), PACER_LOGIN_ENV:"on"};
  const ctx = withLoginIndicators(fakeCtx({home, env, run:realRun,
    which:name=>name==="cursor-agent"?serviceExe:Bun.which(name,{PATH:env.PATH})}));
  mkdirSync(ctx.pacerHome,{recursive:true});
  writeFileSync(join(ctx.pacerHome,"strategy.yaml"),
    "planner: claude-code\nproviders: {claude-code: {}, cursor: {}, codex: {}}\nrouting: [{default: [cursor,codex]}]\nexecution: {worktree: current, launch_mode: headless}\n");
  const strategy = loadStrategy(ctx);
  await terminalEnv(ctx.env,{cwd:ctx.home});
  expect((await computeStatus(ctx,strategy)).executors.ranked.map(r=>r.id)).toContain("cursor");
  const task = createTask(ctx,{brief:{goal:"run once",repo},kind:null,requestedExecutor:"cursor",
    placement:{requested:"current"},timeoutS:10});
  const result = await runTask(ctx,task.id,{loadStrategy,computeStatus,
    hooks:{...defaultHooks,taskKind:async()=>"research"},verifyRepo:async()=>({files:""})});
  expect(result.result?.report).toContain("ran the login Cursor");
  expect(result.executorProvider).toBe("pacer-exec-direct");
  expect(result.state).toBe("done");
  expect(result.attempts).toHaveLength(1);
  expect(readFileSync(loginExe+".calls","utf8").split("\n")).toContain("create-chat");
  expect(existsSync(serviceExe+".calls")).toBe(false);
  writeAgent(serviceExe, valid);
  writeAgent(loginExe, "grok 2.0.6");
  const reversed = await computeStatus(ctx,strategy);
  expect(reversed.providers.find(r=>r.id==="cursor")?.brokenReason).toBe(reason);
  expect(reversed.executors.ranked.map(r=>r.id)).toEqual(["codex"]);
  expect(existsSync(serviceExe+".calls")).toBe(false);
}, 20_000);
