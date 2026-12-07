// GET /canvas-preview/<token>/<view>/<path>[?rev=<hash>] — serves agent-written board HTML
// and project assets to the canvas iframes. Board content is untrusted: the per-project
// token is the only key (no cookie or bearer is read or needed), every response carries a
// `sandbox` CSP so the origin is opaque even when opened top-level, and every refusal is
// the same empty 404 so a probe never learns which check failed. The service checks the
// Host header before this route runs (SEC-3).
import { timingSafeEqual } from "node:crypto";
import { posix } from "node:path";
import { BRIDGE_SOURCE } from "../canvas/bridge";
import { ASSET_FILE_LIMIT, readBoardFile, readIndexFile } from "../canvas/files";
import type { CanvasIndex } from "../canvas/schema";
import { listProjects, listRevisions, listViews, readBlob, viewIndex, type ProjectRow } from "../canvas/store";
import { VIEW_PATTERN } from "../canvas/views";
import type { Ctx } from "../types";

export const PREVIEW_CSP = "sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline' 'self'; style-src 'unsafe-inline' 'self'; img-src 'self' data: blob:; font-src 'self' data:; media-src 'self'; connect-src 'none'; form-action 'none'; base-uri 'none'";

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

function securityHeaders(): Record<string, string> {
  return {
    "Content-Security-Policy": PREVIEW_CSP,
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

const BRIDGE_TAG = Buffer.from(`<script>${BRIDGE_SOURCE}</script>`);
const SCAN_LIMIT = 64 * 1024;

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

/** Index after the open tag `<name ...>` at `i` (the name ends at whitespace, `/` or `>`), or -1.
 *  A `>` inside a quoted attribute value does not end the tag. */
function openTagEnd(p: string, i: number, name: string): number {
  if (p.slice(i, i + name.length + 1).toLowerCase() !== `<${name}`) return -1;
  const next = p[i + name.length + 1];
  if (next === undefined || !" \t\n\f\r/>".includes(next)) return -1;
  let value = false, quote = "";
  for (let k = i + name.length + 1; k < p.length; k++) {
    const c = p[k]!;
    if (quote) { if (c === quote) { quote = ""; value = false; } continue; }
    if (c === ">") return k + 1;
    if (value && (c === '"' || c === "'")) quote = c;
    else if (c === "=") value = true;
    else if (!" \t\n\f\r".includes(c)) value = false;
  }
  return -1;
}

/** Where the bridge goes: right after the head open tag, else right after the doctype, never before
 *  a doctype (that would put the board in quirks mode). With no doctype it goes first, after any BOM.
 *  Returns -1 when the bridge must not be added: a UTF-16 or UTF-32 BOM (the splice would garble the
 *  board), or a leading comment or doctype that does not end within the scanned prefix. The scan is a
 *  linear pass over leading tokens only; it never looks inside script or style text. */
function bridgeOffset(html: Uint8Array): number {
  if (html.length >= 2 && ((html[0] === 0xff && html[1] === 0xfe) || (html[0] === 0xfe && html[1] === 0xff))) return -1;
  const p = Buffer.from(html.subarray(0, SCAN_LIMIT)).toString("latin1");
  const bom = p.startsWith("\xEF\xBB\xBF") ? 3 : 0;
  const truncated = html.length > p.length;
  const start = skipLead(p, bom);
  if (start < 0 || (truncated && start >= p.length)) return -1;
  if (p.slice(start, start + 9).toLowerCase() !== "<!doctype" || !" \t\n\f\r>".includes(p[start + 9] ?? "x")) return bom;
  const gt = p.indexOf(">", start);
  if (gt < 0) return -1;
  const after = gt + 1;
  let i = skipLead(p, after);
  if (i < 0) return after;
  const html0 = openTagEnd(p, i, "html");
  if (html0 >= 0) { i = skipLead(p, html0); if (i < 0) return after; }
  const head = openTagEnd(p, i, "head");
  return head >= 0 ? head : after;
}

function withBridge(html: Uint8Array): Uint8Array {
  const at = bridgeOffset(html);
  if (at < 0) return html;
  return Buffer.concat([html.subarray(0, at), BRIDGE_TAG, html.subarray(at)]);
}

function ok(bytes: Uint8Array, type: string, head: boolean): Response {
  const body = type.startsWith("text/html") ? withBridge(bytes) : bytes;
  const headers: Record<string, string> = { ...securityHeaders(), "Content-Type": type };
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
  const assets = normalizeRel(index.assets ?? DEFAULT_ASSETS);
  if (assets && rel.startsWith(`${assets}/`)) return { board: null };
  return null;
}

function serve(req: Request, ctx: Ctx, url: URL): Response {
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
  const rev = url.searchParams.get("rev");
  if (rev !== null) {
    if (target.board === null || !HASH.test(rev)) return notFound();
    const files = new Set([target.board, rel]);
    const recorded = [...files].some(file => listRevisions(ctx, project.id, file).some(r => r.hash === rev));
    if (!recorded) return notFound();
    const blob = readBlob(ctx, rev);
    return blob ? ok(blob, type, head) : notFound();
  }
  // Boards keep the 5 MiB board cap; shared assets use the 64 MiB asset cap, as export does.
  const file = target.board === null ? readBoardFile(view.root, rel, ASSET_FILE_LIMIT) : readBoardFile(view.root, rel);
  if ("tooLarge" in file) return notFound();
  return ok(file.bytes, type, head);
}

/** GET /canvas-preview/<token>/<view>/<path>[?rev=<hash>]. No cookie or bearer auth: the token is the key.
 *  The Host header check still applies (the service runs it first). Returns null when the path is not a preview path. */
export function canvasPreviewRoute(req: Request, ctx: Ctx): Response | null {
  const url = new URL(req.url);
  if (url.pathname !== PREFIX && !url.pathname.startsWith(`${PREFIX}/`)) return null;
  if (req.method !== "GET" && req.method !== "HEAD") return empty(405);
  if (url.pathname === PREFIX) return notFound();
  try {
    return serve(req, ctx, url);
  } catch {
    // Jail refusals, missing files, hard links and unreadable roots all look the same.
    return notFound();
  }
}
