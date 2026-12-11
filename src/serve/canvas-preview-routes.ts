// GET /canvas-preview/<token>/<view>/<path>[?rev=<hash>][&theme=light|dark] — serves agent-written board HTML
// and project assets to the canvas iframes. Board content is untrusted: the per-project
// token is the only key (no cookie or bearer is read or needed), every response carries a
// `sandbox` CSP so the origin is opaque even when opened top-level, and every refusal is
// the same empty 404 so a probe never learns which check failed. The service checks the
// Host header before this route runs (SEC-3).
import { timingSafeEqual } from "node:crypto";
import { posix } from "node:path";
import { BRIDGE_SOURCE } from "../canvas/bridge";
import { GUARD_SOURCE, defuse } from "../canvas/guard";
import { ASSET_FILE_LIMIT, BOARD_FILE_LIMIT, readBoardFile, readIndexFile } from "../canvas/files";
import type { CanvasIndex } from "../canvas/schema";
import { listProjects, listRevisions, listViews, readBlob, viewIndex, type ProjectRow } from "../canvas/store";
import { VIEW_PATTERN } from "../canvas/views";
import type { Ctx } from "../types";

export const PREVIEW_CSP = "sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline' 'self'; style-src 'unsafe-inline' 'self'; img-src 'self' data: blob:; font-src 'self' data:; media-src 'self'; connect-src 'none'; form-action 'none'; base-uri 'none'; frame-src 'none'; object-src 'none'; worker-src 'none'; require-trusted-types-for 'script'; trusted-types default";
/** For every file that is not a board: opened as a page (an SVG, say) it runs no script at all. */
export const ASSET_CSP = PREVIEW_CSP.replace("sandbox allow-scripts", "sandbox").replace("script-src 'unsafe-inline' 'self'", "script-src 'none'");
/** Chromium: the document, and any frame in it, connects only to the service it came from. Unlike the CSP this covers
 *  WebRTC, `srcdoc` frames, connection hints and the connections a blocked navigation would open. */
export const CONNECTION_ALLOWLIST = "(response-origin)";

const PREFIX = "/canvas-preview";
const TOKEN = /^[0-9a-f]{64}$/;
const HASH = /^[0-9a-f]{64}$/;
const DEFAULT_ASSETS = "system";

const TYPES: Record<string, string> = {
  html: "text/html; charset=utf-8",
  css: "text/css; charset=utf-8",
  js: "text/javascript; charset=utf-8",
  json: "application/json; charset=utf-8",
  svg: "image/svg+xml",
  png: "image/png",
  jpg: "image/jpeg",
  jpeg: "image/jpeg",
  gif: "image/gif",
  webp: "image/webp",
  avif: "image/avif",
  ico: "image/x-icon",
  woff: "font/woff",
  woff2: "font/woff2",
  ttf: "font/ttf",
  otf: "font/otf",
};

function securityHeaders(csp = PREVIEW_CSP): Record<string, string> {
  return {
    "Content-Security-Policy": csp,
    "Connection-Allowlist": CONNECTION_ALLOWLIST,
    // A looked-up name can carry data out; no engine may resolve the names in a board's links ahead of a click.
    "X-DNS-Prefetch-Control": "off",
    "X-Content-Type-Options": "nosniff",
    // Opaque-origin (sandboxed) boards load their own scripts, styles and images as cross-origin
    // no-cors requests; same-origin CORP would block them. The path token stays the only key.
    "Cross-Origin-Resource-Policy": "cross-origin",
    "Referrer-Policy": "no-referrer",
    "Cache-Control": "no-store",
  };
}

const empty = (status: number): Response => new Response(null, { status, headers: securityHeaders() });
const notFound = (): Response => empty(404);

const HEAD_TAGS = Buffer.from(`<script>${GUARD_SOURCE}</script><script>${BRIDGE_SOURCE}</script>`);

/** Puts the board in one theme: `theme-light` or `theme-dark` on its root, and its colour scheme. It waits for the body,
 *  as a class set before the board's own `<html>` tag is read would take the place of the tag's. */
const themeTag = (theme: string): string => `<script>new MutationObserver(function(_,o){if(!document.body)return;o.disconnect();var r=document.documentElement;r.classList.remove("theme-light","theme-dark");r.classList.add("theme-${theme}");r.style.colorScheme="${theme}"}).observe(document,{childList:true,subtree:true})</script>`;
const THEME_TAGS: Record<"light" | "dark", Buffer> = { light: Buffer.from(themeTag("light")), dark: Buffer.from(themeTag("dark")) };
const NO_TAGS = Buffer.alloc(0);

/** Index after the whitespace and comments at `i`, or -1 when a comment has no end in `p`. Comments end
 *  as the HTML tokenizer reads them: `<!-->` and `<!--->` at once, otherwise at the first `-->` or `--!>`.
 *  Every search stops at the terminator it then skips, so the pass is linear in `p`. */
function skipLead(p: string, i: number): number {
  const end = /--!?>/g;
  for (;;) {
    while (i < p.length && " \t\n\f\r".includes(p[i]!)) i++;
    if (!p.startsWith("<!--", i)) return i;
    if (p[i + 4] === ">") { i += 5; continue; }
    if (p.startsWith("->", i + 4)) { i += 6; continue; }
    end.lastIndex = i + 4;
    if (!end.exec(p)) return -1;
    i = end.lastIndex;
  }
}

/** Where the guard and the bridge go: right after the doctype, else first (after any BOM). Nothing before that point can
 *  run script: the prefix holds only whitespace, comments and a doctype, which ends at its first `>` whatever is quoted in
 *  it. They are never put before a doctype the scan can find (that would put the board in quirks mode), nor after any
 *  other tag: where a hostile tag ends is a question the browser may answer differently. */
function headOffset(p: string): number {
  const bom = p.startsWith("\xEF\xBB\xBF") ? 3 : 0;
  const start = skipLead(p, bom);
  if (start < 0 || !/^<!doctype[ \t\n\f\r>]/i.test(p.slice(start, start + 10))) return bom;
  const gt = p.indexOf(">", start);
  return gt < 0 ? bom : gt + 1;
}

/** Every HTML response carries the guard. A UTF-16 page (its byte order mark outranks the Content-Type) is made UTF-8
 *  first, as nothing could be added to it or removed from it otherwise. */
function withScripts(html: Uint8Array, theme: Uint8Array): Uint8Array {
  const utf16 = html[0] === 0xff && html[1] === 0xfe ? "utf-16le" : html[0] === 0xfe && html[1] === 0xff ? "utf-16be" : null;
  const bytes = utf16 ? Buffer.from(new TextDecoder(utf16).decode(html)) : html;
  const p = Buffer.from(bytes).toString("latin1");
  const at = headOffset(p);
  return Buffer.concat([Buffer.from(p.slice(0, at), "latin1"), HEAD_TAGS, theme, Buffer.from(defuse(p.slice(at)), "latin1")]);
}

function ok(bytes: Uint8Array, type: string, board: boolean, head: boolean, theme: string | null): Response {
  const body = type.startsWith("text/html") ? withScripts(bytes, board && (theme === "light" || theme === "dark") ? THEME_TAGS[theme] : NO_TAGS) : bytes;
  const headers: Record<string, string> = { ...securityHeaders(board ? PREVIEW_CSP : ASSET_CSP), "Content-Type": type };
  if (head) headers["Content-Length"] = String(body.length);
  return new Response(head ? null : new Uint8Array(body), { status: 200, headers });
}

/** Refuses empty and malformed tokens (closed projects carry "") before any lookup, then looks the
 *  token up among open projects only, comparing every candidate in constant time. */
function projectByToken(ctx: Ctx, token: string): ProjectRow | null {
  if (!TOKEN.test(token)) return null;
  const wanted = Buffer.from(token);
  let found: ProjectRow | null = null;
  for (const project of listProjects(ctx)) {
    if (!TOKEN.test(project.token)) continue;
    const candidate = Buffer.from(project.token);
    if (candidate.length === wanted.length && timingSafeEqual(candidate, wanted) && !found) found = project;
  }
  return found;
}

/** Decodes each segment once and refuses anything that could change the path's shape. */
function decodeSegments(parts: string[]): string[] | null {
  const out: string[] = [];
  for (const part of parts) {
    let seg: string;
    try { seg = decodeURIComponent(part); } catch { return null; }
    if (!seg || seg === "." || seg === ".." || /[/\\\0]/.test(seg) || /[\x00-\x1f\x7f]/.test(seg)) return null;
    out.push(seg);
  }
  return out;
}

function normalizeRel(value: string): string | null {
  const rel = posix.normalize(value.replace(/\\/g, "/")).replace(/\/+$/, "");
  if (!rel || rel === "." || rel.startsWith("/") || rel.split("/").includes("..")) return null;
  return rel;
}

function servable(index: CanvasIndex, rel: string): { board: string | null } | null {
  const board = index.boards.find(b => normalizeRel(b.file) === rel);
  if (board) return { board: board.file };
  // A Claude Design export is one tree: its boards load support scripts, design system files and attachments from anywhere in it.
  // Hidden files and folders (.env.json, .git/…) are never part of what a board loads.
  if (index.format === "claude-design") return rel.split("/").some(seg => seg.startsWith(".")) ? null : { board: null };
  const assets = normalizeRel(index.assets ?? DEFAULT_ASSETS);
  if (assets && rel.startsWith(`${assets}/`)) return { board: null };
  return null;
}

function serve(req: Request, ctx: Ctx, url: URL, limit: number): Response {
  // The prefix and the empty first segment have already been matched.
  const raw = url.pathname.slice(PREFIX.length + 1).split("/");
  if (raw.length < 3) return notFound();
  const [tokenPart, viewPart, ...pathParts] = raw;
  const project = projectByToken(ctx, tokenPart!);
  if (!project) return notFound();
  const viewName = decodeSegments([viewPart!])?.[0];
  if (!viewName || !VIEW_PATTERN.test(viewName)) return notFound();
  const view = listViews(ctx, project.id).find(v => v.view === viewName && v.state === "ok");
  if (!view) return notFound();
  const segments = decodeSegments(pathParts);
  if (!segments) return notFound();
  const rel = segments.join("/");
  const ext = rel.slice(rel.lastIndexOf(".") + 1).toLowerCase();
  const type = rel.includes(".") ? TYPES[ext] : undefined;
  if (!type) return notFound();
  // A malformed or missing canvas.json keeps serving what its last good version listed, the
  // same entries the scan keeps showing (stored per view when the scan last read it).
  const parsed = readIndexFile(view.root);
  const index = parsed.ok ? parsed.index : viewIndex(ctx, project.id, view.view);
  if (!index) return notFound();
  const target = servable(index, rel);
  if (!target) return notFound();
  const head = req.method === "HEAD";
  const rev = url.searchParams.get("rev"), theme = url.searchParams.get("theme");
  if (rev !== null) {
    if (target.board === null || !HASH.test(rev)) return notFound();
    const files = new Set([target.board, rel]);
    const recorded = [...files].some(file => listRevisions(ctx, project.id, file).some(r => r.hash === rev));
    if (!recorded) return notFound();
    const blob = readBlob(ctx, rev);
    return blob ? ok(blob, type, true, head, theme) : notFound();
  }
  // Boards keep the 5 MiB board cap; shared assets use the 64 MiB asset cap, as export does.
  const file = target.board === null ? readBoardFile(view.root, rel, Math.min(limit, ASSET_FILE_LIMIT)) : readBoardFile(view.root, rel, Math.min(limit, BOARD_FILE_LIMIT));
  if ("tooLarge" in file) return limit < ASSET_FILE_LIMIT ? empty(413) : notFound();
  return ok(file.bytes, type, target.board !== null, head, theme);
}

/** GET /canvas-preview/<token>/<view>/<path>[?rev=<hash>]. No cookie or bearer auth: the token is the key.
 *  The Host header check still applies (the service runs it first). Returns null when the path is not a preview path.
 *  `limit`, for a caller in this process, is the largest file it can take: a larger one is not read, and is a 413. */
export function canvasPreviewRoute(req: Request, ctx: Ctx, limit = Infinity): Response | null {
  const url = new URL(req.url);
  if (url.pathname !== PREFIX && !url.pathname.startsWith(`${PREFIX}/`)) return null;
  if (req.method !== "GET" && req.method !== "HEAD") return empty(405);
  if (url.pathname === PREFIX) return notFound();
  try {
    return serve(req, ctx, url, limit);
  } catch {
    // Jail refusals, missing files, hard links and unreadable roots all look the same.
    return notFound();
  }
}
