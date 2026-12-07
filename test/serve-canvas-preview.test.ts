import { afterEach, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { mkdirSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { startServer } from "../src/serve/http";
import { APP_HEADERS } from "../src/serve/app-routes";
import { PREVIEW_CSP, canvasPreviewRoute } from "../src/serve/canvas-preview-routes";
import { readIndexFile, writeIndexFile, BOARD_FILE_LIMIT } from "../src/canvas/files";
import { closeProject, openProject, recordRevision, upsertView } from "../src/canvas/store";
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

function expectPreviewHeaders(res: Response): void {
  expect(res.headers.get("content-security-policy")).toBe(PREVIEW_CSP);
  expect(res.headers.get("x-content-type-options")).toBe("nosniff");
  expect(res.headers.get("cross-origin-resource-policy")).toBe("same-origin");
  expect(res.headers.get("referrer-policy")).toBe("no-referrer");
  expect(res.headers.get("cache-control")).toBe("no-store");
  expect(res.headers.get("set-cookie")).toBeNull();
}

async function expect404(res: Response): Promise<void> {
  expect(res.status).toBe(404);
  expectPreviewHeaders(res);
  expect(res.headers.get("content-type")).toBeNull();
  expect(await res.text()).toBe("");
}

test("PREVIEW_CSP is the Global Constraints value verbatim", () => {
  expect(PREVIEW_CSP).toBe("sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline' 'self'; style-src 'unsafe-inline' 'self'; img-src 'self' data: blob:; font-src 'self' data:; media-src 'self'; connect-src 'none'; form-action 'none'; base-uri 'none'");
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
  expect(await res.text()).toBe(BOARD);
});

test("assets under the index's assets folder are served with their type; svg keeps the sandbox", async () => {
  const { url } = await serve();
  const css = await fetch(url("system/tokens.css"));
  expect(css.status).toBe(200);
  expect(css.headers.get("content-type")).toBe("text/css; charset=utf-8");
  expectPreviewHeaders(css);
  const png = await fetch(url("system/logo.png"));
  expect(png.status).toBe(200);
  expect(png.headers.get("content-type")).toBe("image/png");
  expect(new Uint8Array(await png.arrayBuffer())).toEqual(PNG);
  const svg = await fetch(url("system/icon.svg"));
  expect(svg.status).toBe(200);
  expect(svg.headers.get("content-type")).toBe("image/svg+xml");
  expectPreviewHeaders(svg);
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
  await expect404(await fetch(url("%2e%2e/secret.html")));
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
  expect(await res.text()).toBe("<p>task copy</p>");
  const encoded = await fetch(url("a.html", project.token, "task%3At-1"));
  expect(await encoded.text()).toBe("<p>task copy</p>");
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
  expect(await res.text()).toBe("<p>old</p>");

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
    ["cookie", "fetch-external", "fetch-v3", "form-submit", "parent-document", "popup", "remote-image", "top-navigation"]);
  const probes = openProject(ctx, { root, repo: null, relPath: null, name: "probes" });
  upsertView(ctx, { projectId: probes.id, view: "base", root, taskId: null, state: "ok" });
  for (const path of [...parsed.index.boards.map(b => b.file), "system/probe.js", "system/probe.css"]) {
    const res = await fetch(`${base}/canvas-preview/${probes.token}/base/${path}`);
    expect(res.status).toBe(200);
    expectPreviewHeaders(res);
  }
});
