// A stand-in for a headless browser that speaks just enough of the DevTools pipe protocol (NUL-terminated JSON on fds 3 and 4)
// to show a built screen, for tests of the loopback report. It logs every request it gets, so a test can see what pacer asked.
import { chmodSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { tmpDir } from "../helpers";

// ---- A browser that speaks just enough DevTools ----

export const png = (w: number, h: number): string => {
  const b = Buffer.alloc(40);
  Buffer.from("\x89PNG\r\n\x1a\n", "latin1").copy(b);
  b.writeUInt32BE(w, 16);
  b.writeUInt32BE(h, 20);
  return b.toString("base64");
};
export const ELEMENT = { selector: "#hi", tag: "h1", rect: { x: 0, y: 0, w: 100, h: 20 }, text: "Hi", color: "rgb(0, 0, 0)", background: "rgba(0, 0, 0, 0)", fontFamily: "Inter", fontSize: 16, fontWeight: 400, lineHeight: 20, radius: [0, 0, 0, 0], padding: [0, 0, 0, 0], gap: null, overflowX: false, overflowY: false, clipped: false, role: "heading", name: "Hi", focusable: false, href: null };

/** `scenario` says what the page does: `ok` loads, `redirect` is sent to another host, `hang` never answers, `script` leaves loopback after loading. */
export function fakeBrowser(scenario: "ok" | "redirect" | "hang" | "script" | "bad-report" | "reset" | "timed-out" | "refused", elements: object[] = [ELEMENT], size = { w: 390, h: 844 }): { path: string; log: () => { method: string; params: Record<string, any> }[] } {
  const dir = tmpDir(), logPath = join(dir, "log.jsonl"), script = join(dir, "fake.js"), path = join(dir, "browser");
  writeFileSync(logPath, "");
  writeFileSync(script, `
const fs = require("fs");
const scenario = ${JSON.stringify(scenario)}, logPath = ${JSON.stringify(logPath)};
const send = m => fs.writeSync(4, JSON.stringify(m) + "\\0");
const reply = (m, result) => send({ id: m.id, ...(m.sessionId ? { sessionId: m.sessionId } : {}), result });
const paused = (url, type, id) => send({ method: "Fetch.requestPaused", sessionId: "S", params: { requestId: id, request: { url, method: "GET" }, resourceType: type, frameId: "T" } });
let buf = "";
fs.createReadStream(null, { fd: 3 }).on("data", chunk => {
  buf += chunk.toString();
  let i;
  while ((i = buf.indexOf("\\0")) >= 0) {
    const m = JSON.parse(buf.slice(0, i));
    buf = buf.slice(i + 1);
    fs.appendFileSync(logPath, JSON.stringify({ method: m.method, params: m.params }) + "\\n");
    handle(m);
  }
});
function handle(m) {
  switch (m.method) {
    case "Target.createBrowserContext": return reply(m, { browserContextId: "C" });
    case "Target.createTarget": return reply(m, { targetId: "T" });
    case "Target.attachToTarget": return reply(m, { sessionId: "S" });
    case "Page.navigate":
      if (scenario === "hang") return;
      if (scenario === "reset") return reply(m, { frameId: "T", errorText: "net::ERR_EMPTY_RESPONSE" });
      if (scenario === "timed-out") return reply(m, { frameId: "T", errorText: "net::ERR_TIMED_OUT" });
      if (scenario === "refused") return reply(m, { frameId: "T", errorText: "net::ERR_CONNECTION_REFUSED" });
      paused(m.params.url, "Document", "r1");
      if (scenario === "redirect") return paused("http://example.com/landing", "Document", "r2");
      paused("http://127.0.0.1:9/app.css", "Stylesheet", "r3");
      paused("http://evil.test/pixel.png", "Image", "r4");
      paused("data:image/gif;base64,R0lGOD", "Image", "r5");
      reply(m, { loaderId: "L1" });
      if (scenario === "script") send({ method: "Page.frameNavigated", sessionId: "S", params: { frame: { id: "T", url: "http://evil.test/" } } });
      return send({ method: "Page.lifecycleEvent", sessionId: "S", params: { name: "load", loaderId: "L1" } });
    case "Page.getFrameTree": return reply(m, { frameTree: { frame: { id: "T" } } });
    case "Page.createIsolatedWorld": return reply(m, { executionContextId: 7 });
    case "Runtime.evaluate": return reply(m, { result: { type: "string", value: scenario === "bad-report" ? "not json" : JSON.stringify({ v: 1, truncated: false, elements: ${JSON.stringify(elements)} }) } });
    case "Page.captureScreenshot": return reply(m, { data: ${JSON.stringify(png(size.w, size.h))} });
    default: return reply(m, {});
  }
}
`);
  writeFileSync(path, `#!/bin/sh\nexec "${process.execPath}" "${script}"\n`);
  chmodSync(path, 0o755);
  return { path, log: () => readFileSync(logPath, "utf8").split("\n").filter(Boolean).map(l => JSON.parse(l)) };
}
