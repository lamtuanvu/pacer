// Board screenshots: finding the browser, its argument vector and life cycle, and (with a browser installed) what a board can reach.
import { afterEach, expect, test } from "bun:test";
import { execFileSync, spawn, type ChildProcess, type SpawnOptions } from "node:child_process";
import { chmodSync, existsSync, mkdtempSync, rmSync, truncateSync, utimesSync, mkdirSync, readdirSync, readFileSync, realpathSync, statSync, writeFileSync } from "node:fs";
import { createSocket } from "node:dgram";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { inflateSync } from "node:zlib";
import { InProcessClient } from "../src/api/client";
import { callOp } from "../src/api/ops";
import { findBrowser } from "../src/canvas/browser-find";
import { reportKey } from "../src/canvas/report";
import type { ProjectState } from "../src/canvas/scan";
import { SCREENSHOT_TIMEOUT_MS, screenshotBoard, stopScreenshots, pruneShots, profileDirs, sweepProfiles } from "../src/canvas/screenshot";
import { canvasPreviewRoute } from "../src/serve/canvas-preview-routes";
import { createTask, updateTask } from "../src/tasks/store";
import type { Ctx } from "../src/types";
import { fakeCtx, tmpDir } from "./helpers";

const HUMAN = { participant: "human" };
const opts = { viewport: { w: 390, h: 844 }, theme: "light" as const };
const failure = async (p: Promise<unknown>) => { try { await p; } catch (e) { return e as { code: string; message: string; hint?: string; data?: unknown }; } throw new Error("did not fail"); };
const TEMP = process.platform === "linux" ? "/tmp" : tmpdir();
const profiles = (pid = process.pid): string[] => readdirSync(TEMP).filter(n => n.startsWith(`pacer-shot-${pid}-`));
const running = (text: string): string[] => Bun.spawnSync(["ps", "-axww", "-o", "pid=,command="]).stdout.toString().split("\n").filter(l => l.includes(text));
const reason = (r: string) => ({ code: "unavailable", message: r, data: { reason: r } });

async function fixture(boards: Record<string, string> = { a: "<p>a</p>" }, ctx: Ctx = fakeCtx()) {
  const root = join(realpathSync(tmpDir()), "design");
  mkdirSync(join(root, "system"), { recursive: true });
  for (const [id, html] of Object.entries(boards)) writeFileSync(join(root, `${id}.html`), `<!doctype html>${html}`);
  writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: "App", boards: Object.keys(boards).map(id => ({ id, file: `${id}.html`, title: id, x: 0, y: 0, w: 400, h: 300, status: "draft" })) }));
  writeFileSync(join(root, "system", "tokens.css"), ":root{--c:rgb(0,0,255)}");
  const state = await callOp(ctx, "canvas.project.open", { path: root }, HUMAN) as ProjectState;
  return { ctx, root, id: state.project.id, token: state.project.token };
}

/** A stand-in for the browser: a program that speaks no protocol. */
function program(body: string): string {
  const path = join(tmpDir(), "browser");
  writeFileSync(path, `#!/bin/sh\n${body}\n`);
  chmodSync(path, 0o755);
  return path;
}
const withBrowser = (path: string) => fakeCtx({ env: { PACER_CANVAS_BROWSER: path } });
/** Really spawns, and keeps what it was asked. */
function recorder() {
  const calls: { command: string; args: string[]; options: SpawnOptions; child: ChildProcess }[] = [];
  return { calls, spawn: (command: string, args: string[], options: SpawnOptions) => { const child = spawn(command, args, options); calls.push({ command, args, options, child }); return child; } };
}

afterEach(() => stopScreenshots());

test("findBrowser honours PACER_CANVAS_BROWSER, and an unusable one means no browser", () => {
  const good = program("exit 0"), plain = join(tmpDir(), "plain");
  writeFileSync(plain, "");
  expect(findBrowser({ PACER_CANVAS_BROWSER: good }, "darwin")).toBe(good);
  for (const bad of ["none", "", join(tmpDir(), "missing"), tmpDir(), plain, "browser"]) expect(findBrowser({ PACER_CANVAS_BROWSER: bad }, process.platform)).toBeNull();
  expect(findBrowser({ PACER_CANVAS_BROWSER: good }, "win32")).toBe(good);
  expect(findBrowser({}, "win32")).toBeNull();
});

test("findBrowser looks for Chrome, Chromium, Edge and Brave, the person's own applications too", () => {
  const home = tmpDir();
  const add = (app: string) => { const dir = join(home, `Applications/${app}.app/Contents/MacOS`); mkdirSync(dir, { recursive: true }); writeFileSync(join(dir, app), ""); chmodSync(join(dir, app), 0o755); return join(dir, app); };
  const brave = add("Brave Browser");
  const system = findBrowser({}, "darwin");
  expect(findBrowser({ HOME: home }, "darwin")).toBe(system ?? brave);
  if (system) expect(system).toMatch(/Chrome|Chromium|Edge|Brave/);
});

test("no browser: no_renderer", async () => {
  const { ctx, id } = await fixture({ a: "x" }, withBrowser("none"));
  expect(await failure(screenshotBoard(ctx, id, "a", opts))).toMatchObject(reason("no_renderer"));
  expect(await failure(callOp(ctx, "canvas.board.screenshot", { id, board: "a" }))).toMatchObject(reason("no_renderer"));
});

test("a program that cannot start or ends at once is no renderer, and leaves nothing", async () => {
  for (const body of ["exit 1", null]) {
    const path = program(body ?? "");
    if (body === null) writeFileSync(path, "\x7fELF not a program");
    const { ctx, id } = await fixture({ a: "x" }, withBrowser(path));
    expect(await failure(screenshotBoard(ctx, id, "a", opts))).toMatchObject(reason("no_renderer"));
    expect(profiles()).toEqual([]);
  }
});

test("the argument vector and environment are exact, hold no token or address, and use no shell", async () => {
  const path = program("sleep 60");
  const { ctx, id, token, root } = await fixture({ a: "x" }, withBrowser(path));
  ctx.env.SECRET_KEY = "secret";
  const r = recorder();
  await failure(screenshotBoard(ctx, id, "a", { ...opts, theme: "dark" }, { spawn: r.spawn, timeoutMs: 200 }));
  const [{ command, args, options }] = r.calls as [typeof r.calls[0]];
  const base = args.find(a => a.startsWith("--user-data-dir="))!.slice("--user-data-dir=".length).replace(/\/profile$/, "");
  expect(base.startsWith(join(TEMP, `pacer-shot-${process.pid}-`))).toBe(true);
  expect(command).toBe(path);
  expect(args).toEqual([
    "--headless=new", "--remote-debugging-pipe", `--user-data-dir=${base}/profile`, "--no-first-run", "--no-default-browser-check",
    "--use-mock-keychain", "--password-store=basic", "--disable-extensions", "--disable-component-extensions-with-background-pages", "--disable-sync",
    "--disable-component-update", "--disable-background-networking", "--disable-breakpad", "--hide-scrollbars",
    "--proxy-server=127.0.0.1:9", "--proxy-bypass-list=<-loopback>", "--host-resolver-rules=MAP * ~NOTFOUND",
    "--webrtc-ip-handling-policy=disable_non_proxied_udp", "--force-webrtc-ip-handling-policy=disable_non_proxied_udp", "about:blank",
  ]);
  expect(options).toEqual({ detached: true, stdio: ["ignore", "ignore", "ignore", "pipe", "pipe"], cwd: base, env: { PATH: "/usr/bin:/bin", HOME: base, TMPDIR: `${base}/tmp`, MAC_CHROMIUM_TMPDIR: `${base}/tmp` } });
  for (const s of [JSON.stringify(args), JSON.stringify(options)]) for (const no of [token, root, "canvas-preview", "secret", "--no-sandbox"]) expect(s).not.toContain(no);
});

test("a browser that never answers is killed with its children at the deadline, and its profile removed", async () => {
  expect(SCREENSHOT_TIMEOUT_MS).toBe(20000);
  const mark = `31${Math.floor(Math.random() * 1e6)}`;
  const { ctx, id, token } = await fixture({ a: "x" }, withBrowser(program(`trap '' TERM\nsleep ${mark} &\nsleep ${mark}`)));
  const r = recorder(), shot = failure(screenshotBoard(ctx, id, "a", opts, { spawn: r.spawn, timeoutMs: 3000 }));
  for (let i = 0; i < 40 && running(`sleep ${mark}`).length < 2; i++) await Bun.sleep(50);
  expect(profiles()).toHaveLength(1);
  expect(statSync(join(TEMP, profiles()[0]!)).mode & 0o777).toBe(0o700);
  expect(running(`sleep ${mark}`)).toHaveLength(2);
  const e = await shot;
  expect(e).toMatchObject(reason("timeout"));
  expect(JSON.stringify([e, e.message, e.hint])).not.toContain(token);
  expect(running(`sleep ${mark}`)).toEqual([]);
  expect(profiles()).toEqual([]);
});

test("a caller that goes away and a service that stops end the browser", async () => {
  const path = program("sleep 60");
  const gone = new AbortController(), { ctx, id } = await fixture({ a: "x" }, withBrowser(path));
  const one = failure(screenshotBoard({ ...ctx, operation: { signal: gone.signal } }, id, "a", opts));
  await Bun.sleep(100);
  expect(profiles()).toHaveLength(1);
  gone.abort();
  expect(await one).toMatchObject({ code: "unavailable" });
  expect(profiles()).toEqual([]);
  const two = failure(screenshotBoard(ctx, id, "a", opts));
  await Bun.sleep(100);
  await stopScreenshots();
  expect(profiles()).toEqual([]);
  expect(await two).toMatchObject({ code: "unavailable" });
});

test("at most two browsers run at once, and the others wait inside their own deadline", async () => {
  const { ctx, id } = await fixture({ a: "x" }, withBrowser(program("sleep 60")));
  const r = recorder(), take = (timeoutMs: number) => failure(screenshotBoard(ctx, id, "a", opts, { spawn: r.spawn, timeoutMs }));
  const all = [take(1200), take(1200), take(600), take(600)];
  await Bun.sleep(300);
  expect(r.calls).toHaveLength(2);
  for (const e of await Promise.all(all)) expect(e).toMatchObject(reason("timeout"));
  expect(r.calls).toHaveLength(2);
  expect(profiles()).toEqual([]);
});

test("a service that stops, and a caller that goes away, leave no screenshot waiting", async () => {
  const { ctx, id } = await fixture({ a: "x" }, withBrowser(program("sleep 60")));
  const r = recorder(), gone = new AbortController(), take = (c: Ctx = ctx) => failure(screenshotBoard(c, id, "a", opts, { spawn: r.spawn, timeoutMs: 5000 }));
  const start = Date.now(), all = [take(), take()], aborted = take({ ...ctx, operation: { signal: gone.signal } }), waiting = take();
  await Bun.sleep(100);
  gone.abort();
  expect(await aborted).toMatchObject(reason("screenshot_failed"));
  await stopScreenshots();
  for (const e of await Promise.all([...all, waiting])) expect(e).toMatchObject(reason("screenshot_failed"));
  expect(Date.now() - start).toBeLessThan(4000);
  expect(r.calls).toHaveLength(2);
  expect(profiles()).toEqual([]);
  // The places are free again.
  expect(await failure(screenshotBoard(ctx, id, "a", opts, { spawn: r.spawn, timeoutMs: 100 }))).toMatchObject(reason("timeout"));
  expect(r.calls).toHaveLength(3);
});

test("a browser that does not start is told apart from none", async () => {
  const none = await fixture({ a: "x" }, withBrowser("none"));
  expect((await failure(screenshotBoard(none.ctx, none.id, "a", opts))).hint).toContain("Screenshots need");
  const path = program("exit 1"), broken = await fixture({ a: "x" }, withBrowser(path));
  expect((await failure(screenshotBoard(broken.ctx, broken.id, "a", opts))).hint).toContain("did not start");
});

test("pictures are kept within a size, and go with their board or project", async () => {
  const { ctx, id } = await fixture({ a: "x", b: "x" }), shots = join(ctx.pacerHome, "canvas", "shots");
  const add = (project: string, board: string, name: string, size: number, age: number) => {
    const path = join(shots, project, board, name);
    mkdirSync(join(path, ".."), { recursive: true });
    writeFileSync(path, ""); truncateSync(path, size); utimesSync(path, Date.now() / 1000 - age, Date.now() / 1000 - age);
    return path;
  };
  const oldest = add("cnv_gone", "x", "1.png", 60, 300), older = add(id, "b", "2.png", 60, 200), kept = add(id, "a", "3.png", 60, 100), now = add(id, "a", "4.png", 60, 400);
  pruneShots(ctx.pacerHome, now, 130);
  expect([oldest, older, kept, now].map(p => existsSync(p))).toEqual([false, false, true, true]);
  const rev = async () => (await callOp(ctx, "canvas.project.get", { id }) as ProjectState).project.rev;
  add(id, "b", "5.png", 1, 0);
  await callOp(ctx, "canvas.board.remove", { id, board: "a", expect_rev: await rev() }, HUMAN);
  expect(readdirSync(join(shots, id))).toEqual(["b"]);
  await callOp(ctx, "canvas.project.close", { id }, HUMAN);
  expect(existsSync(join(shots, id))).toBe(false);
});

test("a killed service's profiles are removed later; a live one's are not", async () => {
  const dir = tmpDir();
  const dead = Bun.spawnSync(["true"]).pid;
  for (const name of [`pacer-shot-${dead}-abc`, `pacer-shot-${process.ppid}-abc`, `${dead}-abc`]) mkdirSync(join(dir, name), { recursive: true });
  sweepProfiles([dir]);
  expect(readdirSync(dir).sort()).toEqual([`pacer-shot-${process.ppid}-abc`, `${dead}-abc`].sort());
});

for (const how of ["SIGTERM", "exit"] as const) test(`a service ended by ${how} in the middle leaves no browser or profile`, async () => {
  const mark = `32${Math.floor(Math.random() * 1e6)}`;
  const { ctx, id } = await fixture({ a: "x" }, withBrowser(program(`sleep ${mark} &\nsleep ${mark}`)));
  const script = join(tmpDir(), "service.ts");
  writeFileSync(script, `import { screenshotBoard } from ${JSON.stringify(join(import.meta.dir, "../src/canvas/screenshot.ts"))};
    const ctx = { ...${JSON.stringify({ home: ctx.home, pacerHome: ctx.pacerHome, now: ctx.now, env: ctx.env })}, run: async () => ({ code: 1, stdout: "", stderr: "" }), which: () => null };
    screenshotBoard(ctx, ${JSON.stringify(id)}, "a", ${JSON.stringify(opts)}).catch(() => {});
    ${how === "exit" ? "setTimeout(() => process.exit(0), 1500)" : ""}`);
  const proc = Bun.spawn([process.execPath, script], { env: { ...process.env }, stdout: "ignore", stderr: "inherit" });
  for (let i = 0; i < 100 && running(`sleep ${mark}`).length < 2; i++) await Bun.sleep(50);
  expect(running(`sleep ${mark}`)).toHaveLength(2);
  if (how === "SIGTERM") proc.kill("SIGTERM");
  await proc.exited;
  if (how === "SIGTERM") expect(proc.signalCode).toBe("SIGTERM");
  await Bun.sleep(100);
  expect(running(`sleep ${mark}`)).toEqual([]);
  expect(profiles(proc.pid)).toEqual([]);
});

test("an executor may only screenshot a project in its own worktree", async () => {
  const ctx = withBrowser("none");
  const inside = await fixture({ a: "x" }, ctx), outside = await fixture({ a: "x" }, ctx);
  const task = createTask(ctx, { brief: { goal: "design", repo: inside.root }, kind: null, requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, task.id, t => { t.worktree = inside.root; });
  const executor: Ctx = { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: task.id } };
  expect(await failure(callOp(executor, "canvas.board.screenshot", { id: outside.id, board: "a" }))).toMatchObject({ code: "not_allowed" });
  expect(await failure(callOp(executor, "canvas.board.screenshot", { id: inside.id, board: "a", view: "task:other" }))).toMatchObject({ code: "not_found" });
  expect(await failure(callOp(executor, "canvas.board.screenshot", { id: inside.id, board: "a" }))).toMatchObject(reason("no_renderer"));
});

test("without a service the operation is refused", async () => {
  const { ctx, id } = await fixture();
  expect(await failure(new InProcessClient(() => ctx, { protocol: 3 }).call("canvas.board.screenshot", { id, board: "a" }))).toMatchObject({ code: "not_allowed" });
});

test("unknown boards and sizes out of range are refused before a browser starts", async () => {
  const { ctx, id } = await fixture({ a: "x" }, withBrowser("none"));
  expect(await failure(screenshotBoard(ctx, id, "b", opts))).toMatchObject({ code: "not_found" });
  for (const viewport of [{ w: 0, h: 10 }, { w: 5000, h: 10 }, { w: 10, h: 9000 }]) expect(await failure(callOp(ctx, "canvas.board.screenshot", { id, board: "a", viewport }))).toMatchObject({ code: "invalid_input" });
});

// ---- With a real browser ----

const browser = findBrowser(process.env, process.platform);
if (!browser) console.warn("canvas-screenshot: real-browser tests skipped, no Chromium-family browser is installed");
else console.warn(`canvas-screenshot: using ${browser}`);
const real = (name: string, run: () => Promise<void>) => test.skipIf(!browser)(name, run, 60000);
const realCtx = () => withBrowser(browser!);
/** Reads the browser's PNGs: 8 bits a channel, not interlaced. */
function pixels(path: string) {
  const file = readFileSync(path), w = file.readUInt32BE(16), h = file.readUInt32BE(20), n = file[25] === 6 ? 4 : 3;
  expect([file[24], [2, 6].includes(file[25]!), file[28]]).toEqual([8, true, 0]);
  const parts: Buffer[] = [];
  for (let at = 8; at < file.length; at += 12 + file.readUInt32BE(at)) if (file.toString("latin1", at + 4, at + 8) === "IDAT") parts.push(file.subarray(at + 8, at + 8 + file.readUInt32BE(at)));
  const raw = inflateSync(Buffer.concat(parts)), row = w * n, out = Buffer.alloc(row * h);
  for (let y = 0; y < h; y++) for (let x = 0; x < row; x++) {
    const a = x >= n ? out[y * row + x - n]! : 0, b = y ? out[(y - 1) * row + x]! : 0, c = y && x >= n ? out[(y - 1) * row + x - n]! : 0;
    const p = a + b - c, pa = Math.abs(p - a), pb = Math.abs(p - b), pc = Math.abs(p - c);
    out[y * row + x] = raw[y * (row + 1) + 1 + x]! + [0, a, b, (a + b) >> 1, pa <= pb && pa <= pc ? a : pb <= pc ? b : c][raw[y * (row + 1)]!]!;
  }
  return { w, h, at: (x: number, y: number) => [...out.subarray((y * w + x) * n, (y * w + x) * n + 3)] };
}
/** Counts the UDP packets that reach this machine. */
async function udpListener() {
  let packets = 0;
  const socket = createSocket("udp4", () => { packets++; });
  await new Promise<void>(done => socket.bind(0, "127.0.0.1", done));
  return { port: socket.address().port, count: () => packets, close: () => socket.close() };
}
/** Listens on this machine and counts what connects. */
async function listener() {
  let connections = 0;
  const server = createServer(s => { connections++; s.on("error", () => {}); s.end("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"); });
  await new Promise<void>(done => server.listen(0, "127.0.0.1", done));
  return { port: (server.address() as { port: number }).port, count: () => connections, close: () => server.close() };
}
const GREEN = "document.body.style.background='rgb(0,255,0)'";

real("a board is shown at the viewport asked for, and the stored picture is used again", async () => {
  const { ctx, root, id, token } = await fixture({ a: `<link rel=stylesheet href="system/tokens.css"><style>body{margin:0;background:var(--c)}</style><body><script>if(innerWidth===390&&innerHeight===844)${GREEN};else document.body.style.background="red"</script><img src="system/p.svg" width=10 height=10 style="display:block">` }, realCtx());
  writeFileSync(join(root, "system", "p.svg"), '<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="#f00"/></svg>');
  const r = recorder(), shot = screenshotBoard(ctx, id, "a", opts, { spawn: r.spawn });
  // What anyone on this machine can see of the browser names neither the token nor the board.
  const seen: string[] = [];
  let on = true;
  const watch = (async () => { while (on) { seen.push(...running(`pacer-shot-${process.pid}-`)); await Bun.sleep(50); } })();
  const got = await shot;
  on = false; await watch;
  expect(seen.length).toBeGreaterThan(0);
  expect(seen.join("\n")).not.toContain(token);
  expect(seen.join("\n")).not.toContain("canvas-preview");
  expect(got).toEqual({ path: join(ctx.pacerHome, "canvas", "shots", id, "a", `${reportKey(ctx, id, "a").key}-390x844-light.png`), width: 390, height: 844 });
  const p = pixels(got.path);
  expect([p.w, p.h]).toEqual([390, 844]);
  expect(p.at(200, 400)).toEqual([0, 255, 0]);
  expect(p.at(5, 5)).toEqual([255, 0, 0]);
  expect(statSync(got.path).mode & 0o777).toBe(0o600);
  expect(statSync(join(got.path, "..")).mode & 0o777).toBe(0o700);
  expect(running(`pacer-shot-${process.pid}-`)).toEqual([]);
  expect(profiles()).toEqual([]);
  expect(await screenshotBoard(ctx, id, "a", opts, { spawn: r.spawn })).toEqual(got);
  expect(r.calls).toHaveLength(1);
  // A change to a shared file makes a new picture; so does a damaged stored one.
  writeFileSync(got.path, "not a picture");
  expect(await screenshotBoard(ctx, id, "a", opts, { spawn: r.spawn })).toEqual(got);
  writeFileSync(join(root, "system", "tokens.css"), ":root{--c:rgb(9,9,9)}");
  expect((await screenshotBoard(ctx, id, "a", opts, { spawn: r.spawn })).path).not.toBe(got.path);
  expect(r.calls).toHaveLength(3);
});

real("light and dark: by the theme class and by the media query", async () => {
  const { ctx, id } = await fixture({
    cls: "<style>body{background:#fff}.theme-dark body{background:#000}</style><body>",
    media: "<style>body{background:#fff}@media(prefers-color-scheme:dark){body{background:#000}}</style><body>",
  }, realCtx());
  for (const board of ["cls", "media"]) for (const [theme, colour] of [["light", 255], ["dark", 0]] as const) {
    const { path } = await callOp(ctx, "canvas.board.screenshot", { id, board, viewport: { w: 100, h: 100 }, theme }) as { path: string };
    expect([board, theme, pixels(path).at(50, 50)]).toEqual([board, theme, [colour, colour, colour]]);
  }
  expect(await callOp(ctx, "canvas.board.screenshot", { id, board: "cls" })).toMatchObject({ width: 400, height: 300 });
});

real("a hostile board reaches no port, file or other address, and stays on the page", async () => {
  const l = await listener();
  try {
    const to = `127.0.0.1:${l.port}`;
    // The board paints itself green, then tries everything; a leak would show at the listener, or as another page.
    const attempts = [
      `fetch("http://${to}/f")`, `new Image().src="http://${to}/i"`, `new WebSocket("ws://${to}/w")`, `navigator.sendBeacon("http://${to}/b")`,
      `new EventSource("http://${to}/e")`, `window.open("http://${to}/o")`, `document.forms[0].submit()`, `fetch("file:///etc/hosts").then(()=>{document.body.style.background="red"})`,
      `var p=new RTCPeerConnection({iceServers:[{urls:"turn:${to}?transport=tcp",username:"a",credential:"b"},{urls:"stun:${to}"}]});p.createDataChannel("x");p.createOffer().then(o=>p.setLocalDescription(o))`,
      `for(const rel of ["preconnect","prefetch","preload","dns-prefetch"]){const k=document.createElement("link");k.rel=rel;k.href="http://${to}/l";document.head.append(k)}`,
      `var f=document.createElement("iframe");f.srcdoc='<img src="http://${to}/s">';document.body.append(f)`, `var g=document.createElement("iframe");g.src="http://${to}/g";document.body.append(g)`,
      `import("http://${to}/m.js").catch(()=>{})`,
    ];
    const nav = (url: string) => `<body style="background:rgb(0,255,0)"><script>location.href=${JSON.stringify(url)}</script>`;
    const { ctx, id } = await fixture({
      all: `<body style="background:rgb(0,255,0)"><form action="http://${to}/p" method=post></form><script>${attempts.map(a => `try{${a}}catch(e){}`).join(";")}</script>`,
      port: nav(`http://${to}/n`), late: `<body style="background:rgb(0,255,0)"><script>addEventListener("load",()=>{location.href="http://${to}/n"})</script>`,
      refresh: `<meta http-equiv=refresh content="0;url=http://${to}/r"><body style="background:rgb(0,255,0)">`,
      file: nav("file:///etc/hosts"), chrome: nav("chrome://version"), api: nav("/v3/hello"), sibling: nav("red.html"), reload: `<body style="background:rgb(0,255,0)"><script>addEventListener("load",()=>location.reload())</script>`,
      blank: `<body style="background:rgb(0,255,0)"><script>addEventListener("load",()=>{location.href="about:blank"})</script>`, red: `<body style="background:red">`,
    }, realCtx());
    for (const board of ["all", "port", "late", "refresh", "file", "chrome", "api", "sibling", "reload", "blank"]) {
      const got = await screenshotBoard(ctx, id, board, { viewport: { w: 300, h: 600 }, theme: "light" }).then(s => pixels(s.path).at(290, 590), e => `${e.message}: ${e.hint}`);
      // A board that leaves has no picture: never one of another page.
      expect([board, got]).toEqual([board, ["port", "late", "refresh", "blank"].includes(board) ? "screenshot_failed: The board left its own page." : [0, 255, 0]]);
    }
    expect(l.count()).toBe(0);
    expect(profiles()).toEqual([]);
  } finally { l.close(); }
});

real("with pacer's own guards gone, the browser still connects nowhere", async () => {
  // The preview route's headers and guard stop most of this already: here the board is served bare, so only the browser's own cage is left.
  const l = await listener();
  try {
    const to = `127.0.0.1:${l.port}`;
    const { ctx, id } = await fixture({ a: "x" }, realCtx());
    const bare = `<!doctype html><body style="margin:0;background:rgb(0,255,0)"><script>
      fetch("http://${to}/f").catch(()=>{});new Image().src="http://${to}/i";new WebSocket("ws://${to}/w");new Worker(URL.createObjectURL(new Blob(['new WebSocket("ws://${to}/k");fetch("http://${to}/k")'])));
      var p=new RTCPeerConnection({iceServers:[{urls:"turn:${to}?transport=tcp",username:"a",credential:"b"},{urls:"stun:${to}"}]});p.createDataChannel("x");p.createOffer().then(o=>p.setLocalDescription(o));
      var k=document.createElement("link");k.rel="preconnect";k.href="http://${to}/";document.head.append(k);
      var f=document.createElement("iframe");f.sandbox="allow-scripts";f.srcdoc='<script>new WebSocket("ws://${to}/s");fetch("http://${to}/s")<\\/script>';document.body.append(f);
      navigator.sendBeacon("http://${to}/b");window.open("http://${to}/o");fetch("/v3/hello");fetch("/canvas-preview/"+"0".repeat(64)+"/base/a.html").then(()=>{document.body.style.background="red"}).catch(()=>{});
      fetch("file:///etc/hosts").then(()=>{document.body.style.background="red"}).catch(()=>{});</script>`;
    const asked: string[] = [];
    const preview = (req: Request) => { asked.push(new URL(req.url).pathname); return new Response(bare, { headers: { "Content-Type": "text/html" } }); };
    const got = await screenshotBoard(ctx, id, "a", opts, { preview });
    expect(pixels(got.path).at(380, 800)).toEqual([0, 255, 0]);
    expect(l.count()).toBe(0);
    expect(asked).toHaveLength(1);
  } finally { l.close(); }
});

real("a long PACER_HOME is no obstacle", async () => {
  const home = tmpDir(), { ctx, id } = await fixture({ a: "x" }, fakeCtx({ home, pacerHome: join(home, "x".repeat(200)), env: { PACER_CANVAS_BROWSER: browser! } }));
  expect(await screenshotBoard(ctx, id, "a", opts)).toMatchObject({ width: 390, height: 844 });
});

real("with pacer's own guards gone, WebRTC sends nothing", async () => {
  const u = await udpListener();
  try {
    const { ctx, id } = await fixture({ a: "x" }, realCtx());
    const to = `127.0.0.1:${u.port}`;
    // STUN, TURN over UDP, and a connection check of a candidate the board names. The slow picture gives them time.
    const bare = `<!doctype html><body><img src="system/slow.svg"><script>(async()=>{
      var p=new RTCPeerConnection({iceServers:[{urls:"stun:${to}"},{urls:"turn:${to}?transport=udp",username:"a",credential:"b"}]}),q=new RTCPeerConnection();
      p.createDataChannel("x");await p.setLocalDescription(await p.createOffer());await q.setRemoteDescription(p.localDescription);
      await q.setLocalDescription(await q.createAnswer());await p.setRemoteDescription(q.localDescription);
      await p.addIceCandidate({candidate:"candidate:1 1 udp 2122260223 127.0.0.1 ${u.port} typ host",sdpMid:"0"});
      document.body.style.background="rgb(0,255,0)"})()</script>`;
    const slow = new ReadableStream({ async start(c) { await Bun.sleep(2500); c.enqueue(new TextEncoder().encode("<svg xmlns='http://www.w3.org/2000/svg'/>")); c.close(); } });
    const got = await screenshotBoard(ctx, id, "a", opts, { preview: req => req.url.includes("slow") ? new Response(slow, { headers: { "Content-Type": "image/svg+xml" } }) : new Response(bare, { headers: { "Content-Type": "text/html" } }) });
    // Green: every attempt was made.
    expect(pixels(got.path).at(380, 800)).toEqual([0, 255, 0]);
    expect(u.count()).toBe(0);
  } finally { u.close(); }
});

real("a board's large files are read one at a time, within the bound, and not after it fails", async () => {
  const { ctx, id, root } = await fixture({ a: `<script>for(let i=0;i<60;i++)document.write('<img src="system/big.png?'+i+'">')</script>` }, realCtx());
  writeFileSync(join(root, "system", "big.png"), "");
  truncateSync(join(root, "system", "big.png"), 63 * 1024 * 1024);
  let read = 0, asked = 0;
  const preview = (req: Request, limit: number) => {
    const res = canvasPreviewRoute(req, ctx, limit)!;
    asked++;
    if (res.ok && req.url.includes("big")) read++;
    return res;
  };
  const e = await failure(screenshotBoard(ctx, id, "a", opts, { preview }));
  expect([e.message, e.hint]).toEqual(["screenshot_failed", "The board's files are too large."]);
  expect(read).toBe(1);
  // The board, the file once, and the refusal that ended it.
  expect(asked).toBe(3);
  await Bun.sleep(300);
  expect(asked).toBe(3);
});

real("a board sees only its own view, under an address that holds no token", async () => {
  const { ctx, id, token } = await fixture({ a: "x" }, realCtx());
  const asked: URL[] = [];
  const page = `<!doctype html><script>for(const u of ["system/a.css","../task:t1/a.css","/canvas-preview/${token}/base/a.css","%2e%2e/%2e%2e/x.css","//127.0.0.1:1/x.css"]){const k=document.createElement("link");k.rel="stylesheet";k.href=u;document.head.append(k)}</script>`;
  const referers: (string | null)[] = [];
  await screenshotBoard(ctx, id, "a", opts, { preview: req => { asked.push(new URL(req.url)); referers.push(req.headers.get("cookie")); return new Response(asked.length === 1 ? page : "", { headers: { "Content-Type": asked.length === 1 ? "text/html" : "text/css" } }); } });
  expect(asked.map(u => u.pathname)).toEqual([`/canvas-preview/${token}/base/a.html`, `/canvas-preview/${token}/base/system/a.css`]);
  expect(referers).toEqual([null, null]);
});

real("an executor's picture is of its own changed copy", async () => {
  const ctx = realCtx(), repo = realpathSync(tmpDir()), worktree = join(realpathSync(tmpDir()), "wt");
  const git = (...args: string[]) => execFileSync("git", ["-c", "user.name=t", "-c", "user.email=t@example.invalid", ...args], { cwd: repo });
  const board = (dir: string, colour: string) => { writeFileSync(join(dir, "design", "a.html"), `<!doctype html><link rel=stylesheet href="system/${colour}.css"><body>`); writeFileSync(join(dir, "design", "system", `${colour}.css`), `body{background:${colour}}`); };
  git("init", "-q");
  mkdirSync(join(repo, "design", "system"), { recursive: true });
  writeFileSync(join(repo, "design", "canvas.json"), JSON.stringify({ v: 1, name: "A", boards: [{ id: "a", file: "a.html", title: "A", x: 0, y: 0, w: 50, h: 50, status: "draft" }] }));
  board(repo, "red");
  git("add", "."); git("commit", "-qm", "x"); git("worktree", "add", "-q", "--detach", worktree);
  const id = (await callOp(ctx, "canvas.project.open", { path: join(repo, "design") }, HUMAN) as ProjectState).project.id;
  board(worktree, "blue");
  const task = createTask(ctx, { brief: { goal: "design", repo }, kind: null, requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, task.id, t => { t.state = "running"; t.worktree = worktree; });
  const colour = async (c: Ctx) => pixels((await callOp(c, "canvas.board.screenshot", { id, board: "a" }) as { path: string }).path).at(25, 25);
  expect(await colour({ ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: task.id } })).toEqual([0, 0, 255]);
  expect(await colour(ctx)).toEqual([255, 0, 0]);
});

real("a board that never ends, crashes or floods fails inside the deadline and leaves nothing", async () => {
  const { ctx, id } = await fixture({
    loop: "<script>for(;;);</script>", late: `<script>addEventListener("load",()=>{for(;;);})</script>`,
    flood: `<script>for(let i=0;i<5000;i++)new Image().src="system/tokens.css?"+i</script>`,
  }, realCtx());
  for (const board of ["loop", "late"]) expect(await failure(screenshotBoard(ctx, id, board, opts, { timeoutMs: 4000 }))).toMatchObject(reason("timeout"));
  expect(await failure(screenshotBoard(ctx, id, "flood", opts))).toMatchObject(reason("screenshot_failed"));
  expect(running(`pacer-shot-${process.pid}-`)).toEqual([]);
  expect(profiles()).toEqual([]);
});

real("a board that changes while it is shown is a conflict, and a missing one fails", async () => {
  const { ctx, id, root } = await fixture({ a: "x" }, realCtx());
  const changing = () => { writeFileSync(join(root, "a.html"), "<p>other</p>"); return new Response("<p>x", { headers: { "Content-Type": "text/html" } }); };
  expect(await failure(screenshotBoard(ctx, id, "a", opts, { preview: changing }))).toMatchObject({ code: "conflict" });
  expect(await failure(screenshotBoard(ctx, id, "a", opts, { preview: () => new Response(null, { status: 404 }) }))).toMatchObject(reason("screenshot_failed"));
  expect(existsSync(join(ctx.pacerHome, "canvas", "shots"))).toBe(false);
});

test("the profile is under PACER_HOME (0700) when the socket path fits, in the temporary directory when it does not; the sweep covers both", async () => {
  const short = mkdtempSync("/tmp/pt-"), here = join(short, "run");
  const { ctx, id } = await fixture({ a: "x" }, fakeCtx({ pacerHome: short, env: { PACER_CANVAS_BROWSER: program("sleep 30") } }));
  const shot = failure(screenshotBoard(ctx, id, "a", opts, { timeoutMs: 1500 }));
  for (let i = 0; i < 40 && !existsSync(here); i++) await Bun.sleep(50);
  const [name] = readdirSync(here);
  expect(name).toStartWith(`pacer-shot-${process.pid}-`);
  expect(statSync(here).mode & 0o777).toBe(0o700);
  expect(statSync(join(here, name!)).mode & 0o777).toBe(0o700);
  expect(profiles()).toEqual([]);
  expect(await shot).toMatchObject(reason("timeout"));
  expect(readdirSync(here)).toEqual([]);
  // a profile of a dead service is swept from PACER_HOME at the next shot, and from both places by sweepProfiles
  const dead = Bun.spawnSync(["true"]).pid, a = tmpDir(), b = tmpDir();
  mkdirSync(join(here, `pacer-shot-${dead}-abc`), { recursive: true });
  for (const d of [a, b]) mkdirSync(join(d, `pacer-shot-${dead}-abc`), { recursive: true });
  sweepProfiles([a, b]);
  expect([readdirSync(a), readdirSync(b)]).toEqual([[], []]);
  await failure(screenshotBoard(ctx, id, "a", opts, { timeoutMs: 300 }));
  expect(readdirSync(here)).toEqual([]);
  rmSync(short, { recursive: true, force: true });
});

test("the service start-up sweep covers PACER_HOME/run as well as the temporary directory", () => {
  expect(profileDirs("/h/.pacer")).toEqual([TEMP, "/h/.pacer/run"]);
});
