import assert from "node:assert/strict";
import { writeFileSync, chmodSync } from "node:fs";
import { join } from "node:path";
const owner = "c5-fixture-owner-token";
writeFileSync(join(process.env.PACER_HOME!, "token"), owner);
chmodSync(join(process.env.PACER_HOME!, "token"), 0o600);
let mode = "";
let upgrades = 0;
let opened: (() => void) | undefined;
const seen: string[] = [];
const server = Bun.serve({ hostname: "127.0.0.1", port: 0,
  fetch(request, server) {
    const path = new URL(request.url).pathname;
    if (path === "/health") return new Response("{}", { headers: { "X-Pacer": "1" } });
    assert.equal(request.headers.get("authorization"), `Bearer ${owner}`);
    if (path === "/v3/hello") return Response.json({ protocol: "3.0.0", ops: [] });
    assert.equal(path, "/v3/tasks/t-20261214-000000-c505/session");
    upgrades++;
    if (mode === "auth") return new Response("refused", { status: 401 });
    if (server.upgrade(request)) return;
    return new Response("upgrade failed", { status: 400 });
  },
  websocket: {
    open(ws) {
      opened?.();
      if (mode === "frame-bound") {
        const frame = Buffer.alloc(5); frame[0] = 3; frame.writeUInt32BE(16 * 1024 * 1024 + 1, 1); ws.sendBinary(frame);
      } else if (mode === "bad-peer") ws.send("{");
      else if (mode === "wrong-frame") ws.sendBinary(Buffer.from([10, 0, 0, 0, 0]));
      else ws.send(JSON.stringify({ type: "control", you: mode !== "refused", reason: mode === "refused" ? "refused" : "granted" }));
    },
    message(_ws, data) { seen.push(typeof data === "string" ? data : "binary"); },
  },
});
try {
  for (const [name, input, control, expected] of [
    ["line-bound", "x".repeat(256 * 1024 + 1) + "\n", false, 2],
    ["bad-input", "{not-json}\n", false, 2],
    ["bad-message", "[]\n", false, 2],
    ["refused", "", true, 1],
    ["frame-bound", "", false, 2],
    ["bad-peer", "", false, 2],
    ["wrong-frame", "", false, 2],
    ["auth", "", false, 1],
  ] as const) {
    mode = name; upgrades = 0; seen.length = 0;
    const ready = new Promise<void>(resolve => opened = resolve);
    const child = Bun.spawn([process.env.PACER_ACCEPTANCE_PACER!, "session", "io", "t-20261214-000000-c505", "--json", "--timeout", "5", ...(control ? ["--control"] : [])], {
      env: { ...process.env, PACER_CORE: "off", PACER_PORT: String(server.port), PACER_LOGIN_ENV: "off" }, stdin: "pipe", stdout: "pipe", stderr: "pipe",
    });
    const timer = setTimeout(() => child.kill(), 8000);
    const out = new Response(child.stdout).text();
    const err = new Response(child.stderr).text();
    try {
      if (input) { await ready; child.stdin.write(input); await child.stdin.flush(); }
      const code = await child.exited;
      const diagnostic = await err;
      assert.equal(code, expected, `${name}: ${diagnostic}`);
      if (name === "line-bound") assert(diagnostic.includes("exceeds 256 KiB"), diagnostic);
      if (name === "refused") assert(diagnostic.includes("Session control was refused"), diagnostic);
      if (name === "frame-bound" || name === "wrong-frame" || name === "bad-peer") assert(diagnostic.includes("session frame"), diagnostic);
      assert.equal(upgrades, 1, `${name}: auth failure must not retry`);
      assert(!seen.includes("binary"), `${name}: malformed input must not be sent`);
      assert(!(await out).includes('"type":"exit"'), name);
    } finally { clearTimeout(timer); child.kill(); await child.exited; }
  }
  console.log("PASS: line/frame bounds, malformed input/peer, refused control, one auth attempt");
} finally { server.stop(true); }
