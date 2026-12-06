import { expect, test } from "bun:test";
import { existsSync, mkdirSync, readFileSync, realpathSync, readdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { loadStrategy, validateStrategy } from "../src/config/strategy";
import { defaultHooks } from "../src/classify/hooks";
import { runTask } from "../src/tasks/runner";
import { computeStatus } from "../src/engine/status";
import { markBroken } from "../src/exec/broken";
import { cursorCliIdentity, cursorCliReason, resolveBuildCli, resolveBuildVersion } from "../src/exec/cursor-cli";
import { validateExecution } from "../src/config/execution";
import { resumeHeadlessFor, resumeLaunchFor } from "../src/exec/launch";
import { planOwnedLaunch } from "../src/plugins/executor-launch-plan";
import { terminalEnv } from "../src/exec/login-env";
import { runAttempt } from "../src/exec/direct";
import { takeoverTask } from "../src/session/takeover";
import { createTask, readTask, updateTask } from "../src/tasks/store";
import { fakeCtx, fakeLoginShell, gitRepo, realRun, tmpDir, withLoginIndicators } from "./helpers";

const valid = "2026.11.30-6facbbb";
const signedOut = "Grok Build is signed out. Run grok login for this account.";
const reason = "Grok Build authentication could not be verified. Run grok login for this account.";
function fixture() {
  const bin = tmpDir(), path = join(bin, "cursor-agent"), calls = join(bin, "calls");
  const ctx = withLoginIndicators(fakeCtx({ which: n => n === "cursor-agent" ? path : "/usr/bin/true",
    env: { PATH: bin + ":/usr/bin:/bin" } }));
  const strategy = validateStrategy({planner:"claude-code", providers:{"claude-code":{}, cursor:{}, codex:{}},
    routing:[{default:["cursor","codex"]}]}, ctx.home);
  const install = (banner: string) => writeFileSync(path, `#!/bin/sh\necho "$1" >> '${calls}'\nprintf '%s\\n' '${banner}'\n`, {mode:0o755});
  return { ctx, strategy, path, calls, install };
}
function installAuthenticated(path: string, product: "cursor" | "grok" = "grok") {
  writeFileSync(path, `#!/bin/sh
case "$1" in
  --version) echo '${product === "cursor" ? valid : "grok 2.0.6"}';;
  --help) echo '  whoami       Show account';;
  whoami) [ "$2 $3" = "--format json" ] && echo '{"status":"authenticated","isAuthenticated":true}';;
  create-chat) echo 'new-chat';;
esac
`, {mode: 0o755});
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
  expect(await cursorCliReason(ctx,path,ctx.env.PATH)).toBe("cursor-agent is not the Cursor CLI (found: unknown). Repoint it to Cursor.");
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
  expect(readFileSync(calls,"utf8")).toBe("--version\n--help\n");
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
  expect(readFileSync(calls,"utf8").trim().split("\n")).toEqual(["--version","--version","--help"]);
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

for (const runner of ["cursor","grok"]) test(`bundled ${runner} executes Grok with an authenticated, private headless prompt`, async () => {
  const home = tmpDir(), bin = tmpDir(), repo = gitRepo();
  const path = join(bin,runner === "cursor" ? "agent" : "grok"), calls = join(bin,"argv");
  writeFileSync(path,`#!/bin/sh
case "$1" in
  --version) echo 'grok 2.0.7 (11c359439e88, public 1.0.98) [unified]';;
  --help) echo '  whoami       Show account';;
  whoami) [ "$2 $3" = "--format json" ] || exit 2; echo '{"status":"authenticated","isAuthenticated":true}';;
  *) printf '%s\\n' "$@" > '${calls}'
     while [ "$#" -gt 0 ]; do
       if [ "$1" = --prompt-file ]; then /usr/bin/grep -q 'PRIVATE_SENTINEL' "$2" || exit 3; echo 'Grok fixture completed'; exit 0; fi
       shift
     done
     exit 4;;
esac
`, {mode:0o755});
  const env = {HOME:home, PATH:`${bin}:${dirname(process.execPath)}:/usr/bin:/bin`, PACER_LOGIN_ENV:"off"};
  const ctx = withLoginIndicators(fakeCtx({home,env,run:realRun,which:name=>Bun.which(name,{PATH:env.PATH})}));
  mkdirSync(ctx.pacerHome,{recursive:true});
  writeFileSync(join(ctx.pacerHome,"strategy.yaml"),
    `planner: claude-code\nproviders: {claude-code: {}, ${runner}: {model: test-model}}\nrouting: [{default: [${runner}]}]\nexecution: {worktree: current, launch_mode: headless}\n`);
  const task = createTask(ctx,{brief:{goal:"PRIVATE_SENTINEL",repo},requestedExecutor:runner,kind:null,placement:{requested:"current"},timeoutS:10});
  const result = await runTask(ctx,task.id,{loadStrategy,computeStatus,hooks:{...defaultHooks,taskKind:async()=>"research"},verifyRepo:async()=>({files:""})});
  expect(result.result?.report).toContain("Grok fixture completed");
  expect(result.executorProvider).toBe("pacer-exec-direct");
  const argv = readFileSync(calls,"utf8").trim().split("\n");
  expect(argv).toContain("--session-id");
  expect(argv).toContain("test-model");
  expect(argv[argv.indexOf("--cwd") + 1]).toBe(realpathSync(repo));
  expect(argv.join(" ")).not.toContain("PRIVATE_SENTINEL");
}, 20_000);

test("Grok rechecks the selected account before launch even when the cached preview was signed in", async () => {
  const {ctx,path} = fixture(), state = join(ctx.home,"auth-state");
  writeFileSync(path,`#!/bin/sh
case "$1" in
  --version) [ -z "$XAI_API_KEY" ] && echo 'grok 2.0.6';;
  --help) echo '  whoami       Show account';;
  whoami) [ -z "$PACER_RUN_GRANT" ] && [ "$2 $3" = "--format json" ] && /bin/cat '${state}';;
esac
`,{mode:0o755});
  const env = {...ctx.env,XAI_API_KEY:"fixture-only",PACER_RUN_GRANT:"fixture-private"};
  writeFileSync(state,'{"status":"authenticated","isAuthenticated":true}');
  const observedAt = ctx.now;
  expect(await cursorCliIdentity(ctx,path,env)).toMatchObject({kind:"grok",signedIn:true,observedAt});
  ctx.now += 5;
  writeFileSync(state,'{"status":"unauthenticated","isAuthenticated":false}');
  expect(await cursorCliIdentity(ctx,path,env,"cursor",true)).toMatchObject({kind:"grok",signedIn:true,observedAt});
  expect(await cursorCliIdentity(ctx,path,env,"cursor",false,true)).toMatchObject({kind:"grok",signedIn:false,reason:signedOut});
  writeFileSync(state,'{"isAuthenticated":true,"status":"unauthenticated"}');
  expect((await cursorCliIdentity(ctx,path,env,"cursor",false,true)).reason).toBe(reason);
});

test("Grok 1.x explicitly signed out from models never receives an undocumented command", async () => {
  const {ctx,path,calls} = fixture();
  writeFileSync(path,`#!/bin/sh
echo "$1" >> '${calls}'
case "$1" in
  --version) echo 'grok 1.0.98 (11c359439e88)';;
  --help) printf '  agent        Run ACP\\n  models       Show models\\n';;
  models) printf 'You are not authenticated.\\n\\nAvailable models:\\n  * grok-4.6\\n';;
  *) exit 3;;
esac
`,{mode:0o755});
  expect(await cursorCliIdentity(ctx,path,ctx.env)).toMatchObject({kind:"grok",signedIn:false,reason:signedOut});
  expect(readFileSync(calls,"utf8")).toBe("--version\n--help\nmodels\n");
});

test("split legacy and migrated aliases select independent native executables", async () => {
  const {ctx,path,install} = fixture();
  install(valid);
  const migrated = join(dirname(path),"agent");
  installAuthenticated(migrated);
  expect(await resolveBuildVersion(ctx,ctx.env.PATH,"cursor")).toMatchObject({kind:"cursor",path});
  expect(await resolveBuildVersion(ctx,ctx.env.PATH,"grok")).toMatchObject({kind:"grok",path:migrated});
  expect(await resolveBuildCli(ctx,ctx.env.PATH,ctx.env,"grok")).toMatchObject({kind:"grok",path:migrated,signedIn:true});
  expect(await resolveBuildCli(ctx,ctx.env.PATH,ctx.env,"grok",true)).toMatchObject({kind:"grok",path:migrated,signedIn:true});
  const grokScript = readFileSync(migrated,"utf8");
  writeFileSync(migrated,readFileSync(path,"utf8"));
  writeFileSync(path,grokScript);
  expect(await resolveBuildVersion(ctx,ctx.env.PATH,"cursor")).toMatchObject({kind:"cursor",path:migrated});
  expect(await resolveBuildCli(ctx,ctx.env.PATH,ctx.env,"cursor")).toMatchObject({kind:"cursor",path:migrated});
  expect(await resolveBuildCli(ctx,ctx.env.PATH,ctx.env,"grok")).toMatchObject({kind:"grok",path,signedIn:true});
});

test("interactive migrated Cursor references its private prompt and Grok resumes the saved session ID", async () => {
  const {ctx,path,strategy} = fixture(), workdir = tmpDir(), dir = tmpDir();
  installAuthenticated(path);
  const task = createTask(ctx,{brief:{goal:"private goal",repo:workdir},requestedExecutor:"cursor",kind:null,timeoutS:10});
  const cfg = {...strategy.providers.cursor,session:"interactive" as const,model:"fixture-model"};
  const plan = await planOwnedLaunch(ctx,{cfg,task,execution:validateExecution(undefined),placement:"current",workdir,dir,brief:task.brief.goal,repoRoots:[workdir]});
  if ("refused" in plan) throw Error(plan.refused);
  expect(plan.launch.argv).toContain("grok");
  expect(plan.launch.argv).toContain("--cwd");
  expect(plan.launch.argv.join(" ")).not.toContain("private goal");
  expect(plan.files.find(f=>f.name==="prompt.md")).toMatchObject({mode:0o600,content:expect.stringContaining("private goal")});
  const grok = {...cfg,id:"grok"};
  const id = crypto.randomUUID();
  const resumed = resumeHeadlessFor(grok,id,"private follow-up",workdir,dir,task.id);
  expect(resumed.argv).toEqual(["grok","--cwd",workdir,"--always-approve","--model","fixture-model","--resume",id,"--output-format","plain","--prompt-file",join(dir,"prompt.md")]);
  expect(readFileSync(join(dir,"prompt.md"),"utf8")).toBe("private follow-up");
  expect(resumeLaunchFor(grok,id,workdir,dir).argv).toEqual(resumed.argv.slice(0,-4));
});

for (const product of ["cursor","grok"] as const) test(`${product} replays a turn captured by the other CLI`, async () => {
  const {ctx,path,strategy} = fixture(), workdir = tmpDir(), dir = tmpDir();
  installAuthenticated(path, product);
  const task = createTask(ctx,{brief:{goal:"original brief",repo:workdir},requestedExecutor:"cursor",kind:null,timeoutS:10});
  const old = crypto.randomUUID();
  task.pendingTurn = {id:`${task.id}#2`, executor:"cursor",at:ctx.now,session:{id:old,source:"assigned",
    ...(product === "cursor" ? {product:"grok"} : {})}};
  const cfg = {...strategy.providers.cursor,session:"headless" as const};
  const plan = await planOwnedLaunch(ctx,{cfg,task,execution:validateExecution(undefined),placement:"current",workdir,dir,brief:task.brief.goal,repoRoots:[workdir]});
  if ("refused" in plan) throw Error(plan.refused);
  expect(plan.turnResume).toBe("replayed");
  expect(plan.agentSession?.product).toBe(product);
  expect(plan.agentSession?.id).not.toBe(old);
  expect(plan.launch.argv).not.toContain(old);
  const content = product === "cursor" ? plan.launch.argv.at(-1) : plan.files.find(f=>f.name==="prompt.md")?.content;
  expect(content).toContain("original brief");
});

test("takeover refuses a legacy Cursor ID before signalling the running task after migration", async () => {
  const {ctx,path} = fixture(), dir = tmpDir();
  installAuthenticated(path);
  const task = createTask(ctx,{brief:{goal:"takeover",repo:dir},requestedExecutor:"cursor",kind:null,timeoutS:10});
  updateTask(ctx,task.id,t=>{
    t.state = "running";
    t.run = {dir,attempt:1,executor:"cursor",startedAt:ctx.now,mode:"current",workdir:dir,logFile:join(dir,"log"),
      agentSession:{id:crypto.randomUUID(),source:"assigned"}};
  });
  await expect(takeoverTask(ctx,task.id)).rejects.toThrow("different product");
  expect(existsSync(join(dir,"takeover.json"))).toBe(false);
  expect(readTask(ctx,task.id)?.takeover).toBeUndefined();
});

test("Grok 1.x preflight authenticates over ACP without opening a session or sending a prompt", async () => {
  const {ctx,path,calls} = fixture();
  writeFileSync(path,`#!${process.execPath}
import {createInterface} from "node:readline";
import {appendFileSync} from "node:fs";
switch (process.argv[2]) {
  case "--version": console.log("grok 1.0.98 (11c359439e88)"); break;
  case "--help": console.log("  agent        Run agent\\n  models       Show models"); break;
  case "models": console.log("Available models:\\n  * grok-4.6"); break;
  case "agent":
    for await (const line of createInterface({input:process.stdin})) {
      const rpc = JSON.parse(line);
      appendFileSync(${JSON.stringify(calls)},rpc.method + "\\n");
      if (rpc.method === "initialize") console.log(JSON.stringify({jsonrpc:"2.0",id:rpc.id,result:{authMethods:[{id:"cached_token"}]}}));
      else if (rpc.method === "authenticate" && rpc.params.methodId === "cached_token" && rpc.params._meta.headless)
        console.log(JSON.stringify({jsonrpc:"2.0",id:rpc.id,result:{}}));
      else process.exit(2);
    }
}
`,{mode:0o755});
  expect(await cursorCliIdentity(ctx,path,ctx.env)).toMatchObject({kind:"grok",signedIn:true});
  expect(readFileSync(calls,"utf8")).toBe("initialize\nauthenticate\n");
});
