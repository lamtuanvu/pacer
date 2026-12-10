import { expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, mkdirSync, readFileSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { gzipSync, brotliCompressSync, deflateSync } from "node:zlib";

const front = process.env.PACER_TEST_FRONT_DOOR;
const cli = join(import.meta.dir, "../src/cli.ts");
const reason = "pacer: native subagents are blocked for this managed attempt. Request child work with `pacer dispatch child --goal ... --request-id ...`.";
const denial = (planner: string) => planner === "cursor"
  ? JSON.stringify({ permission: "deny", user_message: reason }) + "\n"
  : JSON.stringify({ hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: reason } }) + "\n";

test.skipIf(!front)("strict executor guard has byte-exact TS frames and exit codes", () => {
  const root = mkdtempSync(join(tmpdir(), "pacer-cli-guard-"));
  try {
    const cases = [
      { planner: "claude-code", stdin: '{"tool_name":"Agent"}', expected: denial("claude-code") },
      { planner: "claude-code", stdin: '{"tool_name":"Task"}', expected: denial("claude-code") },
      { planner: "codex", stdin: '{"tool_name":"spawn_agent"}', expected: denial("codex") },
      { planner: "cursor", stdin: '{"subagent_type":"Explore"}', expected: denial("cursor") },
      { planner: "claude-code", stdin: "bad json", expected: denial("claude-code") },
      { planner: "claude-code", stdin: "null", expected: denial("claude-code") },
      { planner: "codex", stdin: '{"tool_name":42}', expected: denial("codex") },
      { planner: "codex", stdin: '{"tool_name":"bash"}', expected: denial("codex") },
      { planner: "codex", stdin: "{}", expected: denial("codex"), emptyMarkers: true },
      { planner: "claude-code", stdin: '{"tool_name":"Bash"}', expected: "" },
      { planner: "codex", stdin: Buffer.concat([Buffer.from([0xef, 0xbb, 0xbf]), Buffer.from('{"tool_name":"Bash"}')]), expected: "" },
      ...['"\\ud800"', '1e400', '-1e400', '{"nested":["\\udfff",1e400]}', '{"$serde_json::private::Number":0}'].map(value =>
        ({ planner: "claude-code", stdin: `{"tool_name":"Bash","other":${value}}`, expected: "" })),
      { planner: "claude-code", stdin: Buffer.concat([Buffer.from('{"tool_name":"Bash","other":"'), Buffer.from([0xff]), Buffer.from('"}')]), expected: "" },
      { planner: "cursor", stdin: '{"tool_name":"Bash"}', expected: '{"permission":"allow"}\n' },
      { planner: "unknown", stdin: "bad json", expected: "" },
      { planner: "", stdin: '{"tool_name":"Agent"}', expected: "" },
    ];
    for (const [index, item] of cases.entries()) {
      const args = ["guard", "--planner", item.planner];
      const makeEnv = (runtime: string) => { const home = join(root, `${index}-${runtime}`); mkdirSync(home, { recursive: true }); return { ...process.env, HOME: home, PACER_HOME: join(home, ".pacer"), PACER_ROLE: "executor",
        PACER_ENFORCEMENT_MODE: "strict", PACER_ENFORCEMENT_TOKEN: "invalid", PACER_PORT: "0",
        PACER_CANARY_MARKER: join(home, "canary"), PACER_GUARD_FAILURE_MARKER: join(home, "failed"),
        PACER_CORE_ARGV: JSON.stringify([process.execPath, cli]), PACER_NO_SELF_REPAIR: "1" }; };
      const tsEnv = makeEnv("ts"), rustEnv = makeEnv("rust");
      if ("emptyMarkers" in item) {
        tsEnv.PACER_CANARY_MARKER = rustEnv.PACER_CANARY_MARKER = "";
        tsEnv.PACER_GUARD_FAILURE_MARKER = rustEnv.PACER_GUARD_FAILURE_MARKER = "";
      }
      const run = (program: string, env: typeof tsEnv, prefix: string[] = []) => spawnSync(program, [...prefix, ...args], {
        env, input: item.stdin, encoding: "utf8", timeout: 5000,
      });
      const ts = run(process.execPath, tsEnv, [cli]);
      const rust = run(front!, rustEnv);
      const frame = (result: ReturnType<typeof run>) => [result.status, result.stdout, result.stderr];
      expect(frame(rust), `${index}: ${item.planner}`).toEqual(frame(ts));
      expect(rust.status).toBe(0);
      expect(rust.stdout).toBe(item.expected);
      if (item.expected.includes("deny") && !("emptyMarkers" in item)) {
        expect(readFileSync(rustEnv.PACER_CANARY_MARKER, "utf8")).toBe("native-child.denied");
        expect(readFileSync(rustEnv.PACER_GUARD_FAILURE_MARKER, "utf8")).toBe("guard-report-failed");
      }
    }
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}, 60000);

test.skipIf(!front)("strict guard reports the same authenticated denial request", async () => {
  const root = mkdtempSync(join(tmpdir(), "pacer-cli-guard-report-"));
  const requests: Array<{url: string | undefined; authorization: string | undefined; body: string}> = [];
  const server = createServer((request, response) => {
    let body = "";
    request.on("data", chunk => { body += chunk.toString(); });
    request.on("end", () => {
      requests.push({ url: request.url, authorization: request.headers.authorization, body });
      response.writeHead(200, {"content-type":"application/json"});
      response.end('{"result":{}}');
    });
  });
  await new Promise<void>(resolve => server.listen(0, "127.0.0.1", resolve));
  try {
    const address = server.address();
    if (!address || typeof address === "string") throw Error("no test port");
    const token = `pet_${"0".repeat(64)}`;
    const run = async (program: string, runtime: string, prefix: string[] = []) => {
      const home = join(root, runtime); mkdirSync(home);
      const env = { ...process.env, HOME: home, PACER_HOME: join(home, ".pacer"),
        PACER_ROLE:"executor", PACER_ENFORCEMENT_MODE:"strict", PACER_ENFORCEMENT_TOKEN:token,
        PACER_PORT:String(address.port), PACER_CANARY_MARKER:join(home,"canary"),
        PACER_GUARD_FAILURE_MARKER:join(home,"failed"),
        PACER_CORE_ARGV: JSON.stringify([process.execPath, cli]), PACER_NO_SELF_REPAIR:"1" };
      const child = Bun.spawn([program, ...prefix, "guard", "--planner", "codex"], {
        env, stdin:"pipe", stdout:"pipe", stderr:"pipe",
      });
      await child.stdin.write('{"tool_name":"spawn_agent"}'); await child.stdin.end();
      const [status, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
      expect(existsSync(env.PACER_GUARD_FAILURE_MARKER)).toBe(false);
      expect(readFileSync(env.PACER_CANARY_MARKER,"utf8")).toBe("native-child.denied");
      return [status, stdout, stderr];
    };
    expect(await run(front!, "rust")).toEqual(await run(process.execPath, "ts", [cli]));
    expect(requests).toEqual(Array.from({length:2}, () => ({
      url:"/v3/ops/dispatch.enforcement.denied", authorization:`Bearer ${token}`, body:'{"agent":"codex"}',
    })));
  } finally {
    await new Promise<void>(resolve => server.close(() => resolve()));
    rmSync(root, {recursive:true, force:true});
  }
}, 15000);

test.skipIf(!front)("strict guard closes an open, silent stdin after the hook deadline", async () => {
  const root = mkdtempSync(join(tmpdir(), "pacer-cli-guard-open-"));
  try {
    for (const [runtime, argv] of [["ts", [process.execPath, cli]], ["rust", [front!]]] as const) {
      const home = join(root, runtime); mkdirSync(home);
      const env = { ...process.env, HOME:home, PACER_HOME:join(home,".pacer"), PACER_ROLE:"executor",
        PACER_ENFORCEMENT_MODE:"strict", PACER_ENFORCEMENT_TOKEN:"invalid",
        PACER_CANARY_MARKER:join(home,"canary"), PACER_GUARD_FAILURE_MARKER:join(home,"failed") };
      const child = Bun.spawn([...argv, "guard", "--planner", "codex"], {env, stdin:"pipe", stdout:"pipe", stderr:"pipe"});
      try {
        const completed = await Promise.race([child.exited.then(code => ({code})),
          Bun.sleep(2500).then(() => ({code:-1}))]);
        expect(completed.code, runtime).toBe(0);
        expect(await new Response(child.stdout).text()).toBe(denial("codex"));
        expect(readFileSync(env.PACER_GUARD_FAILURE_MARKER,"utf8")).toBe("guard-report-failed");
      } finally { child.kill(); await child.exited; }
    }
  } finally { rmSync(root,{recursive:true,force:true}); }
}, 10000);

test.skipIf(!front)("strict guard flags malformed and stalled successful denial responses", async () => {
  const root = mkdtempSync(join(tmpdir(), "pacer-cli-guard-body-"));
  let body = "not-json";
  const sockets = new Set<import("node:net").Socket>();
  const server = createServer((_request, response) => {
    response.writeHead(200, {"content-type":"application/json"});
    if (body === "stall") response.flushHeaders();
    else response.end(body);
  });
  server.on("connection", socket => { sockets.add(socket); socket.on("close", () => sockets.delete(socket)); });
  await new Promise<void>(resolve => server.listen(0,"127.0.0.1",resolve));
  try {
    const address = server.address();
    if (!address || typeof address === "string") throw Error("no test port");
    for (const scenario of ["malformed", "stalled", "null", "surrogate", "overflow", "array", "false", "reserved"] as const) {
      body = ({ malformed:"not-json", stalled:"stall", null:"null", surrogate:'"\\ud800"', overflow:"1e400", array:"[]", false:"false", reserved:'{"$serde_json::private::Number":0}' })[scenario];
      for (const [runtime, argv] of [["ts", [process.execPath, cli]], ["rust", [front!]]] as const) {
        const home = join(root, `${scenario}-${runtime}`); mkdirSync(home);
        const env = { ...process.env, HOME:home, PACER_HOME:join(home,".pacer"), PACER_ROLE:"executor",
          PACER_ENFORCEMENT_MODE:"strict", PACER_ENFORCEMENT_TOKEN:`pet_${"0".repeat(64)}`,
          PACER_PORT:String(address.port), PACER_CANARY_MARKER:join(home,"canary"),
          PACER_GUARD_FAILURE_MARKER:join(home,"failed") };
        const child = Bun.spawn([...argv,"guard","--planner","codex"], {env, stdin:"pipe", stdout:"pipe", stderr:"pipe"});
        try {
          await child.stdin.write('{"tool_name":"spawn_agent"}'); await child.stdin.end();
          const completed = await Promise.race([child.exited.then(code => ({code})),
            Bun.sleep(3500).then(() => ({code:-1}))]);
          expect(completed.code, `${scenario}/${runtime}`).toBe(0);
          expect(await new Response(child.stdout).text()).toBe(denial("codex"));
          if (["malformed", "stalled", "null"].includes(scenario))
            expect(readFileSync(env.PACER_GUARD_FAILURE_MARKER,"utf8")).toBe("guard-report-failed");
          else expect(existsSync(env.PACER_GUARD_FAILURE_MARKER)).toBe(false);
        } finally { child.kill(); await child.exited; }
      }
    }
  } finally {
    for (const socket of sockets) socket.destroy();
    await new Promise<void>(resolve => server.close(() => resolve()));
    rmSync(root,{recursive:true,force:true});
  }
}, 20000);

test.skipIf(!front)("other CLI commands and ordinary guards stay forwarded", () => {
  const root = mkdtempSync(join(tmpdir(), "pacer-cli-routing-"));
  try {
    const env: NodeJS.ProcessEnv = { ...process.env, HOME: root, PACER_HOME: join(root, ".pacer"),
      PACER_CORE_ARGV: JSON.stringify([process.execPath, cli]), PACER_NO_SELF_REPAIR: "1" };
    delete env.PACER_WORK_GRANT;
    delete env.PACER_ENFORCEMENT_MODE;
    const cases = [
      { args: ["help"], stdin: "" },
      { args: ["guard", "--planner", "cursor"], stdin: "bad json" },
      { args: ["guard", "--planner", "claude-code"], stdin: '{"tool_name":"Agent"}' },
      { args: ["unknown-command"], stdin: "" },
    ];
    for (const { args, stdin } of cases) {
      const run = (program: string, prefix: string[] = []) => spawnSync(program, [...prefix, ...args], {
        env, input: stdin, encoding: "utf8", timeout: 5000,
      });
      const ts = run(process.execPath, [cli]), rust = run(front!);
      expect([rust.status, rust.stdout, rust.stderr]).toEqual([ts.status, ts.stdout, ts.stderr]);
    }
  } finally { rmSync(root, { recursive: true, force: true }); }
}, 60000);

test.skipIf(!front)("work-grant guard gate preserves TS exit and stderr", () => {
  const root = mkdtempSync(join(tmpdir(), "pacer-cli-guard-grant-"));
  try {
    const env = { ...process.env, HOME: root, PACER_HOME: join(root,".pacer"),
      PACER_ROLE:"executor", PACER_ENFORCEMENT_MODE:"strict", PACER_ENFORCEMENT_TOKEN:"",
      PACER_WORK_GRANT:"grant", PACER_CORE_ARGV:JSON.stringify([process.execPath,cli]), PACER_NO_SELF_REPAIR:"1" };
    const args = ["guard", "--planner", "codex"];
    const run = (program:string, prefix:string[] = []) => spawnSync(program,[...prefix,...args],{
      env, input:'{"tool_name":"spawn_agent"}', encoding:"utf8", timeout:5000,
    });
    const ts = run(process.execPath,[cli]), rust = run(front!);
    expect([rust.status,rust.stdout,rust.stderr]).toEqual([ts.status,ts.stdout,ts.stderr]);
    expect([rust.status,rust.stdout,rust.stderr]).toEqual([2,"","pacer: work grants only allow scoped dispatch commands\n"]);
  } finally { rmSync(root,{recursive:true,force:true}); }
}, 10000);

test.skipIf(!front)("work-grant status gate lets only the installed hook form through, as TS does", () => {
  const root = mkdtempSync(join(tmpdir(), "pacer-cli-status-grant-"));
  try {
    const env = { ...process.env, HOME: root, PACER_HOME: join(root,".pacer"), PACER_ROLE:"executor",
      PACER_WORK_GRANT:"grant", PACER_CORE_ARGV:JSON.stringify([process.execPath,cli]), PACER_NO_SELF_REPAIR:"1" };
    const run = (args:string[], program:string, prefix:string[] = []) => spawnSync(program,[...prefix,...args],{
      env, input:"{}", encoding:"utf8", timeout:5000,
    });
    for (const planner of ["claude-code", "codex", "cursor", "opencode"]) {
      const args = ["status", "--hook", planner], ts = run(args, process.execPath, [cli]), rust = run(args, front!);
      expect([rust.status,rust.stdout,rust.stderr]).toEqual([ts.status,ts.stdout,ts.stderr]);
      expect([rust.status,rust.stdout,rust.stderr]).toEqual([0,"",""]);
    }
    for (const args of [["status"], ["status", "--line"], ["status", "--hook"], ["status", "--hook", "other"], ["status", "--hook", "codex", "--json"]]) {
      const rust = run(args, front!);
      expect([rust.status,rust.stdout,rust.stderr]).toEqual([2,"","pacer: work grants cannot read global status\n"]);
    }
  } finally { rmSync(root,{recursive:true,force:true}); }
}, 60000);

// ADR 0036 removed the paired native startup: an inherited PACER_INTERNAL_NATIVE_BOOTSTRAP is
// ignored by both runtimes, which must still agree on the guard's answer.
test.skipIf(!front)("an inherited native bootstrap variable changes nothing in guard routing", () => {
  const root = mkdtempSync(join(tmpdir(), "pacer-guard-bootstrap-"));
  try {
    for (const value of ["invalid", JSON.stringify({schema:1, argv:["pacer", "serve"], frontVersion:"1.0.0"})]) {
      const env = {...process.env, HOME:root, PACER_HOME:join(root,".pacer"), PACER_ROLE:"executor",
        PACER_ENFORCEMENT_MODE:"strict", PACER_INTERNAL_NATIVE_BOOTSTRAP:value,
        PACER_CORE_ARGV:JSON.stringify([process.execPath,cli]), PACER_NO_SELF_REPAIR:"1"};
      const args = ["guard", "--planner", "invalid"];
      const run = (program:string, prefix:string[] = []) => spawnSync(program,[...prefix,...args],{env,encoding:"utf8",timeout:5000});
      const ts = run(process.execPath,[cli]), rust = run(front!);
      expect([rust.status,rust.stdout,rust.stderr]).toEqual([ts.status,ts.stdout,ts.stderr]);
      const { PACER_INTERNAL_NATIVE_BOOTSTRAP: _ignored, ...without } = env;
      const plain = spawnSync(process.execPath,[cli,...args],{env:without,encoding:"utf8",timeout:5000});
      expect([ts.status,ts.stdout,ts.stderr]).toEqual([plain.status,plain.stdout,plain.stderr]);
    }
  } finally { rmSync(root,{recursive:true,force:true}); }
}, 10000);

test.skipIf(!front)("denial reports follow fetch redirects with the same methods and headers", async () => {
  const root = mkdtempSync(join(tmpdir(), "pacer-guard-redirect-"));
  let status = 302;
  const seen: string[] = [];
  const server = createServer((request,response) => {
    seen.push(`${request.method} ${request.url} ${request.headers.authorization ?? ""}`);
    if (request.url === "/ok") { response.writeHead(200); response.end("{}"); }
    else { response.writeHead(status,{location:"/ok"}); response.end(); }
  });
  await new Promise<void>(resolve => server.listen(0,"127.0.0.1",resolve));
  try {
    const address = server.address(); if (!address || typeof address === "string") throw Error("no port");
    for (status of [301,302,303,307,308]) {
      const results = [];
      for (const [runtime,argv] of [["ts",[process.execPath,cli]],["rust",[front!]]] as const) {
        const home = join(root,`${status}-${runtime}`); mkdirSync(home);
        const env = {...process.env,HOME:home,PACER_HOME:join(home,".pacer"),PACER_ROLE:"executor",
          PACER_ENFORCEMENT_MODE:"strict",PACER_ENFORCEMENT_TOKEN:`pet_${"0".repeat(64)}`,
          PACER_PORT:String(address.port),PACER_GUARD_FAILURE_MARKER:join(home,"failed")};
        seen.length = 0;
        const child = Bun.spawn([...argv,"guard","--planner","codex"],{env,stdin:"pipe",stdout:"pipe",stderr:"pipe"});
        await child.stdin.write('{"tool_name":"Agent"}'); await child.stdin.end();
        const [code,out,err] = await Promise.all([child.exited,new Response(child.stdout).text(),new Response(child.stderr).text()]);
        results.push({code,out,err,failed:existsSync(env.PACER_GUARD_FAILURE_MARKER),seen:[...seen]});
      }
      expect(results[1],String(status)).toEqual(results[0]);
      expect(results[0]?.failed).toBe(false);
    }
  } finally { await new Promise<void>(resolve => server.close(() => resolve())); rmSync(root,{recursive:true,force:true}); }
}, 30000);

test.skipIf(!front)("native guard attributes authenticated denials to the scoped running attempt", async () => {
  const { fakeCtx, tmpDir } = await import("./helpers");
  const { createTask, updateTask } = await import("../src/tasks/store");
  const { registerWork } = await import("../src/dispatch/work");
  const { issueEnforcementToken } = await import("../src/dispatch/enforcement-token");
  const { dispatchDatabase } = await import("../src/dispatch/store");
  const { startServer } = await import("../src/serve/http");
  const ctx = fakeCtx({now: Date.now()/1000});
  const task = createTask(ctx,{brief:{goal:"guard attribution",repo:tmpDir()},kind:"feature",requestedExecutor:null,timeoutS:600});
  registerWork(ctx,task.id); updateTask(ctx,task.id,t => { t.state = "running"; });
  const token = issueEnforcementToken(ctx,task.id,1);
  const server = startServer(() => ({...ctx,now:Date.now()/1000}),{port:0,listener:false,pumpMs:0});
  try {
    for (const argv of [[process.execPath,cli],[front!]]) {
      const child = Bun.spawn([...argv,"guard","--planner","codex"],{env:{...process.env,HOME:ctx.home,PACER_HOME:ctx.pacerHome,
        PACER_ROLE:"executor",PACER_ENFORCEMENT_MODE:"strict",PACER_ENFORCEMENT_TOKEN:token,PACER_PORT:String(server.port)},stdin:"pipe",stdout:"pipe",stderr:"pipe"});
      await child.stdin.write('{"tool_name":"spawn_agent"}'); await child.stdin.end();
      expect(await child.exited).toBe(0); expect(await new Response(child.stdout).text()).toBe(denial("codex"));
      expect(await new Response(child.stderr).text()).toBe("");
    }
    const rows = dispatchDatabase(ctx).query<{task_id:string;data:string},[string]>("SELECT task_id,data FROM work_events WHERE kind=? ORDER BY seq").all("native-child.denied");
    expect(rows.map(row => ({task:row.task_id,...JSON.parse(row.data)}))).toEqual([
      {task:task.id,agent:"codex",attempt:1},{task:task.id,agent:"codex",attempt:1},
    ]);
  } finally { await server.stop(); }
}, 15000);

test.skipIf(!front)("seeded JSON.parse differential", () => {
  const root = mkdtempSync(join(tmpdir(),"pacer-json-seed-"));
  let seed = 0x5882026;
  const next = () => { seed = (Math.imul(seed,1664525)+1013904223) >>> 0; return seed; };
  const values = ['null','true','1e400','"\\ud800"','[1,{},false]','{"x":1}','"\\\\ud800"','01','[', '"\\uZZZZ"'];
  try {
    for (let i=0;i<40;i++) {
      const input = `{"tool_name":${(next() >>> 16)%2 ? '"Bash"' : '"Agent"'},"other":${values[(next() >>> 16)%values.length]}}`;
      const env = {...process.env,HOME:root,PACER_HOME:join(root,".pacer"),PACER_ROLE:"executor",PACER_ENFORCEMENT_MODE:"strict",PACER_ENFORCEMENT_TOKEN:"invalid"};
      const run = (argv:string[]) => spawnSync(argv[0]!,[...argv.slice(1),"guard","--planner","codex"],{env,input,encoding:"utf8",timeout:5000});
      const ts=run([process.execPath,cli]), rust=run([front!]);
      expect([rust.status,rust.stdout,rust.stderr],`seed 0x5882026 case ${i}: ${input}`).toEqual([ts.status,ts.stdout,ts.stderr]);
    }
  } finally { rmSync(root,{recursive:true,force:true}); }
}, 60000);

test.skipIf(!front)("seeded redirect limits and cross-origin authorization match fetch", async () => {
  const root=mkdtempSync(join(tmpdir(),"pacer-redirect-seed-"));
  let chain=0, cross=false; const seen:string[]=[];
  const destination=createServer((req,res)=>{seen.push(`${req.method} ${req.headers.authorization ?? ""}`);res.end("{}");});
  await new Promise<void>(resolve=>destination.listen(0,"127.0.0.1",resolve));
  const dest=destination.address(); if(!dest || typeof dest === "string") throw Error("no destination port");
  const server=createServer((req,res)=>{
    seen.push(`${req.method} ${req.url} ${req.headers.authorization ?? ""}`);
    const step=Number(req.url?.split("/").pop()) || 0;
    if(step < chain) {res.writeHead(307,{location:`/hop/${step+1}`});res.end();}
    else if(cross && !req.url?.startsWith("/hop/")) {res.writeHead(307,{location:`http://127.0.0.1:${dest.port}/end`});res.end();}
    else if(cross) {res.writeHead(307,{location:`http://127.0.0.1:${dest.port}/end`});res.end();}
    else res.end("{}");
  });
  await new Promise<void>(resolve=>server.listen(0,"127.0.0.1",resolve));
  try {
    const address=server.address(); if(!address || typeof address === "string") throw Error("no port");
    for (const scenario of [{chain:20,cross:false},{chain:125,cross:false},{chain:126,cross:false},{chain:127,cross:false},{chain:0,cross:true},{chain:2,cross:true}]) {
      ({chain,cross}=scenario); const results=[];
      for(const [runtime,argv] of [["ts",[process.execPath,cli]],["rust",[front!]]] as const) {
        const home=join(root,`${chain}-${cross}-${runtime}`);mkdirSync(home);
        const env={...process.env,HOME:home,PACER_HOME:join(home,".pacer"),PACER_ROLE:"executor",PACER_ENFORCEMENT_MODE:"strict",PACER_ENFORCEMENT_TOKEN:`pet_${"0".repeat(64)}`,PACER_PORT:String(address.port),PACER_GUARD_FAILURE_MARKER:join(home,"failed")};
        seen.length=0;const child=Bun.spawn([...argv,"guard","--planner","codex"],{env,stdin:"pipe",stdout:"pipe",stderr:"pipe"});
        await child.stdin.write('{}');await child.stdin.end();
        const [code,out,err]=await Promise.all([child.exited,new Response(child.stdout).text(),new Response(child.stderr).text()]);
        results.push({code,out,err,failed:existsSync(env.PACER_GUARD_FAILURE_MARKER),seen:[...seen]});
      }
      expect(results[1],JSON.stringify(scenario)).toEqual(results[0]);
      expect(results[0]!.failed).toBe(chain>126);
      if(cross) expect(results[0]!.seen.at(-1)).toBe("POST ");
    }
  } finally {await new Promise<void>(resolve=>server.close(()=>resolve()));await new Promise<void>(resolve=>destination.close(()=>resolve()));rmSync(root,{recursive:true,force:true});}
}, 30000);


test.skipIf(!front)("fetch response byte decoding matches the native guard", async () => {
  const root = mkdtempSync(join(tmpdir(), "pacer-guard-decoding-"));
  const cases = [
    { name: "BOM", body: Buffer.concat([Buffer.from([0xef, 0xbb, 0xbf]), Buffer.from("{}")]) },
    { name: "invalid UTF-8", body: Buffer.concat([Buffer.from('{"x":"'), Buffer.from([255]), Buffer.from('"}')]) },
    { name: "gzip", body: gzipSync("{}"), encoding: "gzip" },
    { name: "brotli", body: brotliCompressSync("{}"), encoding: "br" },
    { name: "deflate", body: deflateSync("{}"), encoding: "deflate" },
    { name: "large", body: Buffer.from('"' + "a".repeat(11 * 1024 * 1024) + '"') },
    { name: "ignored charset", body: Buffer.from('{"x":"é"}') },
  ];
  let current = cases[0]!;
  const server = createServer((_req, res) => {
    res.setHeader("content-type", "application/json; charset=iso-8859-1");
    if (current.encoding) res.setHeader("content-encoding", current.encoding);
    res.end(current.body);
  });
  await new Promise<void>(resolve => server.listen(0, "127.0.0.1", resolve));
  try {
    const address = server.address();
    if (!address || typeof address === "string") throw Error("no test port");
    for (const [index, item] of cases.entries()) {
      current = item;
      for (const [runtime, argv] of [["ts", [process.execPath, cli]], ["rust", [front!]]] as const) {
        const home = join(root, `${index}-${runtime}`); mkdirSync(home);
        const env = { ...process.env, HOME: home, PACER_HOME: join(home, ".pacer"), PACER_ROLE: "executor",
          PACER_ENFORCEMENT_MODE: "strict", PACER_ENFORCEMENT_TOKEN: `pet_${"0".repeat(64)}`,
          PACER_PORT: String(address.port), PACER_GUARD_FAILURE_MARKER: join(home, "failed"),
          PACER_CORE_ARGV: JSON.stringify([process.execPath, cli]), PACER_NO_SELF_REPAIR: "1" };
        const child = Bun.spawn([...argv, "guard", "--planner", "codex"], { env, stdin: "pipe", stdout: "pipe", stderr: "pipe" });
        await child.stdin.write('{}'); await child.stdin.end();
        const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
        expect([code, stdout, stderr, existsSync(env.PACER_GUARD_FAILURE_MARKER)], `${item.name} ${runtime}`).toEqual([0, denial("codex"), "", false]);
      }
    }
  } finally { await new Promise<void>(resolve => server.close(() => resolve())); rmSync(root, { recursive: true, force: true }); }
}, 120000);
