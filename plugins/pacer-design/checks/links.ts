import { posix } from "node:path";
import { cssRefs, decodeEntities, type HtmlDoc } from "./html";
import type { CheckContext, Finding } from "./types";

/** A reference to a local file: a project-relative path, or `outside` when it leaves the project folder. */
export type Local = { path: string } | { outside: string };

/**
 * A local file named by an address in a file at `fromFile` (project-relative). Null for what is not a file of the project:
 * fragments, other schemes, and remote addresses (those are the network rule's).
 */
export function resolveLocal(value: string, fromFile: string): Local | null {
  const raw = decodeEntities(value).trim().replace(/[\u0000-\u001f\u007f]/g, "");
  if (!raw || raw.startsWith("#") || /^[a-z][a-z0-9+.-]*:/i.test(raw) || /^[\\/]{2}/.test(raw)) return null;
  let path = raw.replace(/[?#].*$/s, "");
  if (!path) return null;
  try { path = decodeURIComponent(path); } catch { /* keep it as written */ }
  path = path.replace(/\\/g, "/");
  if (path.startsWith("/")) return { outside: raw.slice(0, 80) };
  const resolved = posix.normalize(posix.join(posix.dirname(fromFile), path));
  if (resolved === ".." || resolved.startsWith("../")) return { outside: raw.slice(0, 80) };
  return { path: resolved };
}

const FILE_ATTRS: Record<string, readonly string[]> = {
  img: ["src"], script: ["src"], source: ["src"], video: ["src", "poster"], audio: ["src"], iframe: ["src"], embed: ["src"], track: ["src"], input: ["src"], object: ["data"],
};
const stylesheet = (rel: string | undefined) => /\bstylesheet\b/i.test(rel ?? "");

/** Local files the board loads (not links): `src`, `poster`, `<link>` hrefs, `url()` and `@import`, each with the node it comes from. */
export interface Asset { ref: string; from: string; selector: string }
export function boardAssets(doc: HtmlDoc, boardFile: string): { assets: Asset[]; stylesheets: string[] } {
  const assets: Asset[] = [], sheets: string[] = [];
  const add = (value: string, selector: string, from = boardFile) => {
    const local = resolveLocal(value, from);
    if (local === null) return;
    assets.push({ ref: value, from, selector });
  };
  for (const node of doc.nodes) {
    for (const attr of FILE_ATTRS[node.tag] ?? []) if (node.attrs[attr] !== undefined) add(node.attrs[attr]!, node.selector);
    if (node.tag === "link" && node.attrs.href !== undefined && /\b(stylesheet|icon|preload|modulepreload|manifest)\b/i.test(node.attrs.rel ?? "")) {
      add(node.attrs.href, node.selector);
      const local = stylesheet(node.attrs.rel) ? resolveLocal(node.attrs.href, boardFile) : null;
      if (local && "path" in local) sheets.push(local.path);
    }
  }
  for (const { selector, ref } of doc.inline) add(ref.value, selector);
  return { assets, stylesheets: sheets };
}

/** Stylesheets a stylesheet pulls in with a local `@import`, and every local file it names. */
export function sheetRefs(css: string, fromFile: string): { imports: string[]; files: Local[] } {
  const imports: string[] = [], files: Local[] = [];
  for (const ref of cssRefs(css)) {
    const local = resolveLocal(ref.value, fromFile);
    if (!local) continue;
    files.push(local);
    if (ref.kind === "import" && "path" in local) imports.push(local.path);
  }
  return { imports, files };
}

const LINK_LIMIT = 500;

/** The stylesheets a board links and, through local `@import`, what they pull in (a few levels, a few files), whose text is known. */
export function linkedSheets(doc: HtmlDoc, ctx: CheckContext): { path: string; selector: string; text: string }[] {
  const out: { path: string; selector: string; text: string }[] = [];
  if (!ctx.boardFile || !ctx.stylesheets) return out;
  const visited = new Set<string>();
  let queue: { path: string; selector: string; depth: number }[] = [];
  for (const node of doc.nodes) if (node.tag === "link" && stylesheet(node.attrs.rel) && node.attrs.href !== undefined) {
    const local = resolveLocal(node.attrs.href, ctx.boardFile);
    if (local && "path" in local) queue.push({ path: local.path, selector: node.selector, depth: 0 });
  }
  while (queue.length) {
    const next: typeof queue = [];
    for (const { path, selector, depth } of queue) {
      if (visited.has(path) || visited.size >= 32) continue;
      visited.add(path);
      const text = ctx.stylesheets[path];
      if (text === undefined) continue;
      out.push({ path, selector, text });
      if (depth < 3) for (const imported of sheetRefs(text, path).imports) next.push({ path: imported, selector, depth: depth + 1 });
    }
    queue = next;
  }
  return out;
}

/** `link.board`: a link to an `.html` file that is not a board of the project. Needs the board index. */
export function linkFindings(doc: HtmlDoc, ctx: CheckContext): Finding[] {
  const out: Finding[] = [];
  if (!ctx.boardFile || !ctx.boardFiles) return out;
  for (const node of doc.nodes) {
    if ((node.tag !== "a" && node.tag !== "area") || node.attrs.href === undefined || out.length >= LINK_LIMIT) continue;
    const local = resolveLocal(node.attrs.href, ctx.boardFile);
    if (!local || !/\.html?$/i.test("path" in local ? local.path : local.outside.replace(/[?#].*$/, ""))) continue;
    const where = "path" in local ? local.path : local.outside;
    if ("path" in local && ctx.boardFiles.has(local.path)) continue;
    out.push({ rule: "link.board", severity: "block", message: `link to ${where}, which is not a board in the project's index (add it to canvas.json or fix the link)`, ...(node.selector ? { selector: node.selector } : {}) });
  }
  return out;
}

/** `asset.missing`: a local file the board, or a stylesheet it links, names and that does not exist. Needs a way to tell. */
export function assetFindings(doc: HtmlDoc, ctx: CheckContext): Finding[] {
  const out: Finding[] = [];
  if (!ctx.boardFile || !ctx.exists) return out;
  const seen = new Set<string>();
  const report = (local: Local, selector: string, inSheet?: string) => {
    const key = `${selector}\0${"path" in local ? local.path : local.outside}\0${inSheet ?? ""}`;
    if (seen.has(key) || out.length >= LINK_LIMIT) return;
    seen.add(key);
    const named = "path" in local ? local.path : local.outside;
    if ("outside" in local) out.push({ rule: "asset.missing", severity: "block", message: `${inSheet ? `${inSheet} refers to` : "refers to"} ${named}, which is outside the project folder`, ...(selector ? { selector } : {}) });
    else if (ctx.exists!(local.path) === false) out.push({ rule: "asset.missing", severity: "block", message: `${inSheet ? `${inSheet} refers to` : "refers to"} ${named}, which does not exist`, ...(selector ? { selector } : {}) });
  };
  const { assets } = boardAssets(doc, ctx.boardFile);
  for (const asset of assets) { const local = resolveLocal(asset.ref, asset.from); if (local) report(local, asset.selector); }
  for (const sheet of linkedSheets(doc, ctx)) for (const local of sheetRefs(sheet.text, sheet.path).files) report(local, sheet.selector, sheet.path);
  return out;
}

/** The project-relative path of a linked stylesheet's `href`, or null. */
export const stylesheetPath = (boardFile: string | undefined) => (href: string): string | null => {
  if (!boardFile) return null;
  const local = resolveLocal(href, boardFile);
  return local && "path" in local ? local.path : null;
};

