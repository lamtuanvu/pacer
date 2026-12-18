/** Loopback static server for the app-update fixture feed: `bun app-update-feed.ts <dir> <port> <log>`. */
import { appendFileSync, existsSync, lstatSync, readFileSync } from "node:fs";
import { basename, join } from "node:path";

const [dir, portText, log] = process.argv.slice(2);
if (!dir || !portText || !log) throw Error("usage: app-update-feed <dir> <port> <log>");
const port = Number(portText);
Bun.serve({
  hostname: "127.0.0.1",
  port,
  fetch(request) {
    const name = basename(decodeURIComponent(new URL(request.url).pathname));
    const path = join(dir, name);
    const ok = /^[A-Za-z0-9._-]+$/.test(name) && existsSync(path) && lstatSync(path).isFile();
    appendFileSync(log, `${new Date().toISOString()} ${request.method} /${name} ${ok ? 200 : 404}\n`);
    if (!ok) return new Response("not found", { status: 404 });
    const bytes = readFileSync(path);
    return new Response(bytes, { headers: { "content-type": name.endsWith(".json") ? "application/json" : "application/octet-stream", "content-length": String(bytes.length) } });
  },
});
appendFileSync(log, `${new Date().toISOString()} listening on ${port}\n`);
