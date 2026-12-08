import { afterEach, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { mkdirSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { connect } from "node:net";
import { join } from "node:path";
import { startServer } from "../src/serve/http";
import { APP_HEADERS } from "../src/serve/app-routes";
import { BRIDGE_SOURCE } from "../src/canvas/bridge";
import { GUARD_SOURCE } from "../src/canvas/guard";
import { ASSET_CSP, PREVIEW_CSP, canvasPreviewRoute } from "../src/serve/canvas-preview-routes";
import { readIndexFile, writeIndexFile, BOARD_FILE_LIMIT } from "../src/canvas/files";
import { closeProject, openProject, recordRevision, upsertView } from "../src/canvas/store";
import { scanProject } from "../src/canvas/scan";
import { fakeCtx, tmpDir } from "./helpers";

const stops: (() => void)[] = [];
afterEach(() => { while (stops.length) stops.pop()!(); });

const BOARD = "<!doctype html><html><body><h1>A</h1></body></html>";
const PNG = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);

function writeProject(root: string, boardText = BOARD): void {
  mkdirSync(join(root, "system"), { recursive: true });
  writeIndexFile(root, {
    v: 1, name: "A", assets: "system",
    boards: [
      { id: "a", file: "a.html", title: "A", x: 0, y: 0, w: 100, h: 100, status: "draft" },
      { id: "big", file: "big.html", title: "Big", x: 0, y: 0, w: 100, h: 100, status: "draft" },
      { id: "esc", file: "escape.html", title: "Esc", x: 0, y: 0, w: 100, h: 100, status: "draft" },
    ],
  });
  writeFileSync(join(root, "a.html"), boardText);
  writeFileSync(join(root, "big.html"), Buffer.alloc(BOARD_FILE_LIMIT + 1, 0x61));
  writeFileSync(join(root, "secret.html"), "<p>not in the index</p>");
  writeFileSync(join(root, "system", "tokens.css"), ":root { --ink: #000; }");
  writeFileSync(join(root, "system", "logo.png"), PNG);
  writeFileSync(join(root, "system", "icon.svg"), "<svg xmlns='http://www.w3.org/2000/svg'/>");
  writeFileSync(join(root, "system", "notes.txt"), "plain text is not served");
}

async function serve() {
  const ctx = fakeCtx(); mkdirSync(ctx.pacerHome, { recursive: true });
  await Bun.write(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders:\n  claude-code: {}\n  codex: {}\n");
  const outside = join(tmpDir(), "outside");
  mkdirSync(outside, { recursive: true });
  writeFileSync(join(outside, "loot.html"), "<p>outside</p>");
  const root = join(tmpDir(), "design", "a");
  writeProject(root);
  symlinkSync(join(outside, "loot.html"), join(root, "escape.html"));
  symlinkSync(outside, join(root, "system", "out"));
  const project = openProject(ctx, { root, repo: null, relPath: null, name: "A" });
  upsertView(ctx, { projectId: project.id, view: "base", root, taskId: null, state: "ok" });
  const s = startServer(() => ctx, { port: 0, tailMs: 20, pumpMs: 0, opDeps: { spawnRunner: () => 1 } });
  stops.push(s.stop);
  const base = `http://127.0.0.1:${s.port}`;
  const url = (path: string, token = project.token, view = "base") => `${base}/canvas-preview/${token}/${view}/${path}`;
  return { ctx, s, root, project, base, url };
}

const BRIDGE_TAG = `<script>${GUARD_SOURCE}</script><script>${BRIDGE_SOURCE}</script>`;
/** Removes the one injected guard and bridge (asserting there is exactly one) so the board's own bytes can be compared. */
function unbridged(html: string): string {
  expect(html.split(BRIDGE_TAG).length - 1).toBe(1);
  return html.replace(BRIDGE_TAG, "");
}

function expectPreviewHeaders(res: Response, csp = PREVIEW_CSP): void {
  expect(res.headers.get("content-security-policy")).toBe(csp);
  expect(res.headers.get("connection-allowlist")).toBe("(response-origin)");
  expect(res.headers.get("x-dns-prefetch-control")).toBe("off");
  expect(res.headers.get("x-content-type-options")).toBe("nosniff");
  expect(res.headers.get("cross-origin-resource-policy")).toBe("cross-origin");
  expect(res.headers.get("referrer-policy")).toBe("no-referrer");
  expect(res.headers.get("cache-control")).toBe("no-store");
  expect(res.headers.get("set-cookie")).toBeNull();
}

/** Sends the request line byte for byte, so no client URL parser can normalise the encoding. */
function rawGet(port: number, path: string): Promise<{ status: number; head: string; body: string }> {
  return new Promise((resolve, reject) => {
    const socket = connect(port, "127.0.0.1");
    let data = "";
    socket.on("data", chunk => { data += chunk.toString("latin1"); });
    socket.on("error", reject);
    socket.on("end", () => {
      const [head = "", body = ""] = data.split("\r\n\r\n");
      resolve({ status: Number(head.split(" ")[1]), head: head.toLowerCase(), body });
    });
    socket.write(`GET ${path} HTTP/1.1\r\nHost: 127.0.0.1:${port}\r\nConnection: close\r\n\r\n`);
  });
}

async function expect404(res: Response): Promise<void> {
  expect(res.status).toBe(404);
  expectPreviewHeaders(res);
  expect(res.headers.get("content-type")).toBeNull();
  expect(await res.text()).toBe("");
}

test("PREVIEW_CSP is the Global Constraints value, then only tighter directives", () => {
  expect(PREVIEW_CSP).toBe("sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline' 'self'; style-src 'unsafe-inline' 'self'; img-src 'self' data: blob:; font-src 'self' data:; media-src 'self'; connect-src 'none'; form-action 'none'; base-uri 'none'; frame-src 'none'; object-src 'none'; worker-src 'none'; require-trusted-types-for 'script'; trusted-types default");
});

test("ASSET_CSP lets no file but a board run script", () => {
  expect(ASSET_CSP).toStartWith("sandbox; default-src 'none'; script-src 'none'; ");
  expect(ASSET_CSP).not.toContain("allow-");
  expect(ASSET_CSP.split("; ").slice(3)).toEqual(PREVIEW_CSP.split("; ").slice(3));
});

test("app CSP gains frame-src 'self' and nothing else changes", () => {
  expect(APP_HEADERS["Content-Security-Policy"]).toBe("default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data: blob:; connect-src 'self'; frame-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'");
});

test("non-preview paths are not handled by the route", () => {
  const ctx = fakeCtx();
  expect(canvasPreviewRoute(new Request("http://127.0.0.1/v3/hello"), ctx)).toBeNull();
  expect(canvasPreviewRoute(new Request("http://127.0.0.1/canvas-previewx/a"), ctx)).toBeNull();
});

test("a valid token and board path is served without auth, with the sandbox headers", async () => {
  const { url } = await serve();
  const res = await fetch(url("a.html"));
  expect(res.status).toBe(200);
  expect(res.headers.get("content-type")).toBe("text/html; charset=utf-8");
  expectPreviewHeaders(res);
  expect(unbridged(await res.text())).toBe(BOARD);
});

test("assets under the index's assets folder are served with their type; svg keeps the sandbox", async () => {
  const { url } = await serve();
  const css = await fetch(url("system/tokens.css"));
  expect(css.status).toBe(200);
  expect(css.headers.get("content-type")).toBe("text/css; charset=utf-8");
  expectPreviewHeaders(css, ASSET_CSP);
  const png = await fetch(url("system/logo.png"));
  expect(png.status).toBe(200);
  expect(png.headers.get("content-type")).toBe("image/png");
  expect(new Uint8Array(await png.arrayBuffer())).toEqual(PNG);
  const svg = await fetch(url("system/icon.svg"));
  expect(svg.status).toBe(200);
  expect(svg.headers.get("content-type")).toBe("image/svg+xml");
  expectPreviewHeaders(svg, ASSET_CSP);
});

test("unknown, empty, short and closed tokens all return an empty 404", async () => {
  const { ctx, base, url, project } = await serve();
  await expect404(await fetch(url("a.html", "0".repeat(64))));
  await expect404(await fetch(url("a.html", "abc")));
  await expect404(await fetch(`${base}/canvas-preview//base/x.html`));
  await expect404(await fetch(`${base}/canvas-preview//base/a.html`));
  await expect404(await fetch(`${base}/canvas-preview/`));
  await expect404(await fetch(`${base}/canvas-preview`));
  await expect404(await fetch(url("a.html", project.token.toUpperCase())));
  const old = project.token;
  closeProject(ctx, project.id);
  await expect404(await fetch(url("a.html", old)));
});

test("traversal, symlink escapes, unlisted files, unknown types and oversize boards return 404", async () => {
  const { url } = await serve();
  await expect404(await fetch(url("..%2f..%2fetc%2fpasswd")));
  await expect404(await fetch(url("system%2f..%2fsecret.html")));
  await expect404(await fetch(url("system/..%2f..%2foutside%2floot.html")));
  await expect404(await fetch(url("escape.html")));
  await expect404(await fetch(url("system/out/loot.html")));
  await expect404(await fetch(url("secret.html")));
  await expect404(await fetch(url("canvas.json")));
  await expect404(await fetch(url("system/notes.txt")));
  await expect404(await fetch(url("system/missing.css")));
  await expect404(await fetch(url("system")));
  await expect404(await fetch(url("big.html")));
  await expect404(await fetch(url("a.html%00.png")));
  await expect404(await fetch(url("%E0%A4%A")));
});

test("raw encoded paths: dot segments are normalised inside the view, encoded slashes are refused", async () => {
  const { s, project } = await serve();
  const prefix = `/canvas-preview/${project.token}/base`;
  const expectRaw404 = async (path: string) => {
    const res = await rawGet(s.port, path);
    expect(res.status).toBe(404);
    expect(res.head).toContain(`content-security-policy: ${PREVIEW_CSP.toLowerCase()}`);
    expect(res.head).toContain("cross-origin-resource-policy: cross-origin");
    expect(res.body).toBe("");
  };
  // Bun's server resolves %2e%2e and %2e as dot segments before routing, so system/%2e%2e/a.html
  // arrives as the listed board a.html: the jail and index checks then apply to that resolved path.
  expect((await rawGet(s.port, `${prefix}/system/%2e%2e/a.html`)).status).toBe(200);
  expect((await rawGet(s.port, `${prefix}/system/%2E/tokens.css`)).status).toBe(200);
  // Resolved dot segments that leave the view's path land on a non-view or non-preview path.
  await expectRaw404(`${prefix}/%2e%2e/secret.html`);
  await expectRaw404(`${prefix}/system/%2e%2e/secret.html`);
  // Encoded slashes and backslashes survive to the route, which decodes per segment and refuses them.
  await expectRaw404(`${prefix}/..%2fsecret.html`);
  await expectRaw404(`${prefix}/system%2f..%2fsecret.html`);
  await expectRaw404(`${prefix}/system%2ftokens.css`);
  await expectRaw404(`${prefix}/system%5ctokens.css`);
  await expectRaw404(`${prefix}/a.html%00`);
  // Escaping the preview prefix entirely reaches the ordinary authenticated routes.
  expect((await rawGet(s.port, `${prefix}/%2e%2e/%2e%2e/%2e%2e/v3/hello`)).status).toBe(401);
});

test("HEAD returns 200 with the security headers and no body", async () => {
  const { url } = await serve();
  const res = await fetch(url("a.html"), { method: "HEAD" });
  expect(res.status).toBe(200);
  expect(res.headers.get("content-type")).toBe("text/html; charset=utf-8");
  expectPreviewHeaders(res);
  expect(await res.text()).toBe("");
});

test("non-GET methods return 405", async () => {
  const { url } = await serve();
  const res = await fetch(url("a.html"), { method: "POST", body: "x" });
  expect(res.status).toBe(405);
  expectPreviewHeaders(res);
  expect(await res.text()).toBe("");
});

test("the app cookie and a bearer change nothing and are never echoed", async () => {
  const { url, s } = await serve();
  const plain = await fetch(url("a.html"));
  const withCookie = await fetch(url("a.html"), { headers: { cookie: "pacer_session=deadbeef", authorization: `Bearer ${s.token}` } });
  expect(withCookie.status).toBe(plain.status);
  expect([...withCookie.headers.entries()].sort()).toEqual([...plain.headers.entries()].sort());
  expect(withCookie.headers.get("set-cookie")).toBeNull();
  expect(await withCookie.text()).toBe(await plain.text());
});

test("a task view serves the worktree copy; a missing view row is 404", async () => {
  const { ctx, project, url } = await serve();
  const wt = join(tmpDir(), "wt", "design", "a");
  writeProject(wt, "<p>task copy</p>");
  await expect404(await fetch(url("a.html", project.token, "task:t-1")));
  upsertView(ctx, { projectId: project.id, view: "task:t-1", root: wt, taskId: "t-1", state: "ok" });
  const res = await fetch(url("a.html", project.token, "task:t-1"));
  expect(res.status).toBe(200);
  expect(unbridged(await res.text())).toBe("<p>task copy</p>");
  const encoded = await fetch(url("a.html", project.token, "task%3At-1"));
  expect(unbridged(await encoded.text())).toBe("<p>task copy</p>");
  upsertView(ctx, { projectId: project.id, view: "task:t-1", root: wt, taskId: "t-1", state: "missing" });
  await expect404(await fetch(url("a.html", project.token, "task:t-1")));
  await expect404(await fetch(url("a.html", project.token, "task:t-2")));
});

test("?rev serves a recorded revision of that project and file only", async () => {
  const { ctx, project, url } = await serve();
  const old = new TextEncoder().encode("<p>old</p>");
  const hash = createHash("sha256").update(old).digest("hex");
  recordRevision(ctx, { projectId: project.id, view: "task:t-9", file: "a.html", hash, author: "test", at: 1 }, old);
  const res = await fetch(`${url("a.html")}?rev=${hash}`);
  expect(res.status).toBe(200);
  expect(res.headers.get("content-type")).toBe("text/html; charset=utf-8");
  expectPreviewHeaders(res);
  expect(unbridged(await res.text())).toBe("<p>old</p>");

  // A blob recorded for another file or another project is not reachable.
  const other = new TextEncoder().encode("<p>other</p>");
  const otherHash = createHash("sha256").update(other).digest("hex");
  recordRevision(ctx, { projectId: project.id, view: "base", file: "big.html", hash: otherHash, author: "test", at: 2 }, other);
  await expect404(await fetch(`${url("a.html")}?rev=${otherHash}`));
  const foreign = openProject(ctx, { root: join(tmpDir(), "b"), repo: null, relPath: null, name: "B" });
  const third = new TextEncoder().encode("<p>third</p>");
  const thirdHash = createHash("sha256").update(third).digest("hex");
  recordRevision(ctx, { projectId: foreign.id, view: "base", file: "a.html", hash: thirdHash, author: "test", at: 3 }, third);
  await expect404(await fetch(`${url("a.html")}?rev=${thirdHash}`));
  await expect404(await fetch(`${url("a.html")}?rev=${"f".repeat(64)}`));
  await expect404(await fetch(`${url("a.html")}?rev=nothex`));
  await expect404(await fetch(`${url("system/tokens.css")}?rev=${hash}`));
});

test("a foreign Host header gets 421", async () => {
  const { url } = await serve();
  expect((await fetch(url("a.html"), { headers: { host: "evil.example" } })).status).toBe(421);
});

test("the hostile-surface probe project parses and every probe board and helper is served", async () => {
  const { ctx, base } = await serve();
  const root = join(import.meta.dir, "..", "conformance", "canvas-surface", "project");
  const parsed = readIndexFile(root);
  if (!parsed.ok) throw new Error(parsed.error);
  expect(parsed.index.boards.map(b => b.id).sort()).toEqual(
    ["bridge-flood", "connection-hints", "cookie", "fetch-external", "fetch-v3", "form-submit", "link-focus", "nav-app", "nav-external", "nav-port", "nav-svg", "nav-v3", "parent-document", "popup", "prefetch", "remote-image", "tauri-ipc", "top-navigation", "webrtc", "webrtc-frames"]);
  const probes = openProject(ctx, { root, repo: null, relPath: null, name: "probes" });
  upsertView(ctx, { projectId: probes.id, view: "base", root, taskId: null, state: "ok" });
  for (const path of [...parsed.index.boards.map(b => b.file), "system/probe.js", "system/probe.css", "system/script.svg"]) {
    const res = await fetch(`${base}/canvas-preview/${probes.token}/base/${path}`);
    expect(res.status).toBe(200);
    expectPreviewHeaders(res, path.startsWith("system/") ? ASSET_CSP : PREVIEW_CSP);
  }
});

test("the internal listener serves a front-door preview only under x-pacer-auth preview", async () => {
  const ctx = fakeCtx(); mkdirSync(ctx.pacerHome, { recursive: true });
  const root = join(tmpDir(), "design", "a");
  writeProject(root);
  const project = openProject(ctx, { root, repo: null, relPath: null, name: "A" });
  upsertView(ctx, { projectId: project.id, view: "base", root, taskId: null, state: "ok" });
  const internal = "i".repeat(64);
  const s = startServer(() => ctx, { port: 0, pumpMs: 0, internal: { token: internal } });
  stops.push(s.stop);
  const path = `http://127.0.0.1:${s.port}/canvas-preview/${project.token}/base/a.html`;
  const host = { host: `127.0.0.1:${s.port}` };
  const res = await fetch(path, { headers: { ...host, authorization: `Bearer ${internal}`, "x-pacer-auth": "preview" } });
  expect(res.status).toBe(200);
  expectPreviewHeaders(res);
  expect(unbridged(await res.text())).toBe(BOARD);
  // A preview kind never reaches other routes, and the internal credential is still required.
  const other = await fetch(`http://127.0.0.1:${s.port}/v3/hello`, { headers: { ...host, authorization: `Bearer ${internal}`, "x-pacer-auth": "preview" } });
  expect(other.status).toBe(404);
  expect((await fetch(path, { headers: { ...host, "x-pacer-auth": "preview" } })).status).toBe(401);
});

// ---- Final-review fix wave ----

test("a malformed or missing canvas.json keeps serving the last good index's boards and assets (I2)", async () => {
  const { ctx, root, project, url } = await serve();
  scanProject(ctx, project.id); // the scan stores the last good index
  writeFileSync(join(root, "canvas.json"), "{ half written");
  let res = await fetch(url("a.html"));
  expect(res.status).toBe(200);
  expect(unbridged(await res.text())).toBe(BOARD);
  expect((await fetch(url("system/tokens.css"))).status).toBe(200);
  // Still only what that index listed.
  expect((await fetch(url("secret.html"))).status).toBe(404);
  rmSync(join(root, "canvas.json"));
  res = await fetch(url("a.html"));
  expect(res.status).toBe(200);
  expectPreviewHeaders(res);
});

test("an asset over the board cap is served up to the 64 MiB asset cap (R16)", async () => {
  const { root, url } = await serve();
  const big = Buffer.alloc(6 * 1024 * 1024, 7);
  writeFileSync(join(root, "system", "photo.png"), big);
  const res = await fetch(url("system/photo.png"));
  expect(res.status).toBe(200);
  expect((await res.arrayBuffer()).byteLength).toBe(big.length);
});

test("a board that is not UTF-8 is served byte for byte (QA-1)", async () => {
  const { root, url } = await serve();
  const bytes = new Uint8Array([0x3c, 0x70, 0x3e, 0xff, 0xfe, 0xc3, 0x28, 0x80, 0x3c, 0x2f, 0x70, 0x3e]);
  writeFileSync(join(root, "a.html"), bytes);
  const res = await fetch(url("a.html"));
  expect(res.status).toBe(200);
  // The board's own bytes (not valid UTF-8) are kept exactly; only the bridge is added in front.
  const tag = new TextEncoder().encode(BRIDGE_TAG);
  expect(new Uint8Array(await res.arrayBuffer())).toEqual(new Uint8Array([...tag, ...bytes]));
});

test("the guard, then the bridge, go right after the doctype, once, for live and ?rev responses", async () => {
  const { ctx, root, project, url } = await serve();
  const cases: [string, string][] = [
    ["<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><title>T</title></head><body><script>1</script></body></html>", "<!DOCTYPE html>"],
    ["<!doctype html><html><body><p>x</p></body></html>", "<!doctype html>"],
    ["\ufeff<!-- hi -->\n<!doctype html>\n<!-- c --><html>\n<HEAD data-x=\"1\"><title>T</title>", "\ufeff<!-- hi -->\n<!doctype html>"],
    ["<p>no doctype</p>", ""],
  ];
  for (const [board, before] of cases) {
    writeFileSync(join(root, "a.html"), board);
    const res = await fetch(url("a.html"));
    const text = new TextDecoder("utf-8", { ignoreBOM: true }).decode(await res.arrayBuffer());
    expect(text.startsWith(before + "<script>")).toBe(true);
    expect(text.split("<script>(function(){").length - 1).toBe(2);
    expect(unbridged(text)).toBe(board);
    expectPreviewHeaders(res);
    // The doctype stays first: nothing but whitespace and comments precedes it.
    if (/doctype/i.test(board)) expect(text.indexOf(BRIDGE_TAG)).toBeGreaterThan(text.toLowerCase().indexOf("<!doctype"));
    // The same bytes through ?rev= carry the bridge too.
    const bytes = new TextEncoder().encode(board);
    const hash = createHash("sha256").update(bytes).digest("hex");
    recordRevision(ctx, { projectId: project.id, view: "base", file: "a.html", hash, author: "test", at: 1 }, bytes);
    expect(unbridged(new TextDecoder("utf-8", { ignoreBOM: true }).decode(await (await fetch(`${url("a.html")}?rev=${hash}`)).arrayBuffer()))).toBe(board);
  }
});

test("HEAD reports the injected length, and non-HTML responses are untouched", async () => {
  const { url } = await serve();
  const live = await (await fetch(url("a.html"))).arrayBuffer();
  const head = await fetch(url("a.html"), { method: "HEAD" });
  expect(Number(head.headers.get("content-length"))).toBe(live.byteLength);
  expect(live.byteLength).toBeGreaterThan(BOARD.length);
  const css = await fetch(url("system/tokens.css"));
  expect(await css.text()).toBe(":root { --ink: #000; }");
  const png = new Uint8Array(await (await fetch(url("system/logo.png"))).arrayBuffer());
  expect([...png]).toEqual([...PNG]);
  const svg = await (await fetch(url("system/icon.svg"))).text();
  expect(svg).toBe("<svg xmlns='http://www.w3.org/2000/svg'/>");
});

test("the splice keeps the bridge after the doctype for long, odd or hostile leading comments", async () => {
  const { root, url } = await serve();
  const get = async (board: string | Uint8Array) => {
    writeFileSync(join(root, "a.html"), board);
    return new TextDecoder("utf-8", { ignoreBOM: true }).decode(await (await fetch(url("a.html"))).arrayBuffer());
  };
  // A license comment far longer than 8 KiB before the doctype.
  const long = `<!-- ${"x".repeat(40_000)} -->\n<!doctype html><html><head></head><body></body></html>`;
  let text = await get(long);
  expect(text.indexOf(BRIDGE_TAG)).toBeGreaterThan(text.toLowerCase().indexOf("<!doctype"));
  expect(unbridged(text)).toBe(long);
  // Comment forms: `<!-->`, `<!--->` and `--!>` end a comment as the tokenizer reads them.
  for (const lead of ["<!-->", "<!--->", "<!-- a --!>", "<!-- a <!-- b -->"]) {
    const board = `${lead}<!doctype html><html><head></head><body></body></html>`;
    text = await get(board);
    expect(text.startsWith(`${lead}<!doctype html><script>`)).toBe(true);
    expect(unbridged(text)).toBe(board);
  }
  // A crafted prefix cannot push the bridge into the middle of the board's markup.
  const crafted = "<!--><title>t</title><!-- --><!doctype html><p>x</p>";
  text = await get(crafted);
  // (The first real token is not a doctype, so the page is quirks anyway and the bridge goes first.)
  expect(text.startsWith("<script>")).toBe(true);
  expect(unbridged(text)).toBe(crafted);
  // However long the comment, the guard is there, and after the doctype.
  const huge = `<!-- ${"x".repeat(70_000)} --><!doctype html><p>x</p>`;
  text = await get(huge);
  expect(text.indexOf(BRIDGE_TAG)).toBe(huge.indexOf("<p>"));
  expect(unbridged(text)).toBe(huge);
  // A comment or doctype with no end: the rest of the page is inside it, and the guard is in front.
  for (const board of ["<!-- x", "<!doctype html <p"]) expect(await get(board)).toBe(BRIDGE_TAG + board);
});

test("no board code can come before the guard, however the first tags are written", async () => {
  const { root, url } = await serve();
  const evil = "<script>evil()</script>";
  for (const board of [
    // The browser ends these tags at the first `>`; a scan that pairs the quotes would not.
    `<!doctype html><head ="${">"}${evil}">`, `<!doctype html><html ="${">"}${evil}"><head>`, `<!doctype html><html a=/"${">"}${evil}"><head>`,
    `<!doctype html PUBLIC "${">"}${evil}"><head>`, `<!doctypehtml>${evil}`, `<!--->-${evil}--><!doctype html><head>`,
    `<!--x--!>${evil}--><!doctype html>`, `<!--<!-->${evil}--><!doctype html>`, `<?xml version="1.0"?>${evil}<!doctype html>`,
    `\0<!doctype html>${evil}`, `\ufeff\ufeff<!doctype html>${evil}`, `</p>${evil}<!doctype html>`,
  ]) {
    writeFileSync(join(root, "a.html"), board);
    const text = new TextDecoder("utf-8", { ignoreBOM: true }).decode(await (await fetch(url("a.html"))).arrayBuffer());
    expect(text.indexOf(BRIDGE_TAG)).toBeGreaterThanOrEqual(0);
    expect(text.indexOf(BRIDGE_TAG)).toBeLessThan(text.indexOf(evil));
    expect(unbridged(text)).toBe(board);
  }
});

test("a board is served with no link, srcdoc or declarative shadow root, live and ?rev", async () => {
  const { ctx, root, project, url } = await serve();
  const board = `<!doctype html><link rel=preconnect href="//x"><iframe srcdoc="x"></iframe><p><template shadowrootmode=open></template></p>`;
  writeFileSync(join(root, "a.html"), board);
  const sha = createHash("sha256").update(board).digest("hex");
  recordRevision(ctx, { projectId: project.id, view: "base", file: "a.html", hash: sha, author: "test", at: 1 }, new TextEncoder().encode(board));
  for (const path of ["a.html", `a.html?rev=${sha}`]) {
    const res = await fetch(url(path)), html = (await res.text()).replace(BRIDGE_TAG, "");
    expect({ path, status: res.status }).toEqual({ path, status: 200 });
    expect(html).toContain("<iframe");
    expect(html).not.toMatch(/<link|srcdoc=|shadowrootmode=/i);
  }
});

test("a UTF-16 board is served as UTF-8 with the guard", async () => {
  const { root, url } = await serve();
  const le = Buffer.concat([Buffer.from([0xff, 0xfe]), Buffer.from("<!doctype html><p>h\u00ef</p>", "utf16le")]);
  const be = Buffer.from(le); be.swap16(); // FE FF + big-endian text
  for (const bytes of [le, be]) {
    writeFileSync(join(root, "a.html"), bytes);
    expect(await (await fetch(url("a.html"))).text()).toBe(`<!doctype html>${BRIDGE_TAG}<p>h\u00ef</p>`);
  }
});

test("only a board runs script: an SVG, or an HTML file in the assets folder, opened as a page does not", async () => {
  const { root, url } = await serve();
  writeFileSync(join(root, "system", "page.html"), "<!doctype html><script>1</script>");
  writeFileSync(join(root, "system", "UPPER.SVG"), "<svg xmlns='http://www.w3.org/2000/svg'><script>1</script></svg>");
  for (const path of ["system/icon.svg", "system/UPPER.SVG", "system/page.html", "system/tokens.css"]) {
    const res = await fetch(url(path));
    expect(res.status).toBe(200);
    expectPreviewHeaders(res, ASSET_CSP);
  }
  expect((await fetch(url("a.html"))).headers.get("content-security-policy")).toBe(PREVIEW_CSP);
});

test("placement is linear time on many comments and ignores a doctype inside a script", async () => {
  const { root, url } = await serve();
  const get = async (board: string) => {
    writeFileSync(join(root, "a.html"), board);
    const t0 = performance.now();
    const text = await (await fetch(url("a.html"))).text();
    return { text, ms: performance.now() - t0 };
  };
  const many = `${"<!--a-->".repeat(40)}<p>x</p>`;
  const slow = await get(many);
  expect(slow.ms).toBeLessThan(500);
  expect(unbridged(slow.text)).toBe(many);
  expect(slow.text.startsWith("<script>")).toBe(true);
  const run = `${"<!--a-->".repeat(8000)}<p>x</p>`;
  expect((await get(run)).ms).toBeLessThan(500);
  const dense = "<!--".repeat(15_000) + "<!doctype html>";
  expect((await get(dense)).ms).toBeLessThan(500);
  // `--!>` comments, with and without a far `-->`: each search stops at the comment it skips.
  const bangs = "<!--a--!>".repeat(7000);
  for (const body of [`${bangs}<p>x</p>`, `${bangs}<p>x</p><!-- z -->`]) {
    const r = await get(body);
    expect(r.ms).toBeLessThan(500);
    expect(unbridged(r.text)).toBe(body);
  }
  const quoted = `<!doctype html><html data-a='x>y'><head data-b = "a > b"><title>t</title>`;
  const q = await get(quoted);
  expect(q.text.startsWith(`<!doctype html><script>`)).toBe(true);
  expect(unbridged(q.text)).toBe(quoted);
  // `-->` and a doctype inside a script string belong to the script: the bridge stays before it.
  const trap = `<!-- a --><script>var s = "<!-- x --> <!doctype html><head>";</script><p>y</p>`;
  const r = await get(trap);
  expect(r.text.startsWith("<script>")).toBe(true);
  expect(r.text.indexOf(BRIDGE_TAG)).toBeLessThan(r.text.indexOf('var s = '));
  expect(unbridged(r.text)).toBe(trap);
});

test("?theme adds one script after the bridge, to a board and for light or dark only", async () => {
  const { url, ctx, project } = await serve();
  const text = async (path: string) => (await fetch(url(path))).text();
  const plain = await text("a.html"), hash = scanProject(ctx, project.id).state.boards.find(b => b.id === "a")!.hash;
  for (const theme of ["light", "dark"]) for (const path of [`a.html?theme=${theme}`, `a.html?rev=${hash}&theme=${theme}`]) {
    const body = await text(path), at = plain.indexOf(BRIDGE_TAG) + BRIDGE_TAG.length;
    expect(body.startsWith(plain.slice(0, at) + "<script>")).toBe(true);
    expect(body.endsWith(plain.slice(at))).toBe(true);
    expect(body.slice(at)).toContain(`theme-${theme}`);
    expect(Number((await fetch(url(path), { method: "HEAD" })).headers.get("content-length"))).toBe(Buffer.byteLength(body));
  }
  for (const bad of ["", "blue", "dark%22);alert(1)//", "Dark"]) expect(await text(`a.html?theme=${bad}`)).toBe(plain);
  expect(await text("system/tokens.css?theme=dark")).toBe(":root { --ink: #000; }");
});
