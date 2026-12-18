import { posix } from "node:path";
import type { CanvasCheckParams, HostClient } from "@pacer/plugin";
import { boardAssets, checkBoardReports, componentSignatures, parseHtml, readReport, resolveLocal, sheetRefs, type CheckContext, type Finding, type RenderedReport } from "../checks";
import { sourceHash } from "../system/source";
import { parseTokens, TokenError, type TokenSet } from "../system/tokens";
import { folder, projectAccess, ToolError } from "./access";

type Entry = { name: string; kind: "file" | "directory" | "symlink" | "other" };
/** The files of one project by project-relative path (`/` separators), as the host granted them. `list` is `[]` for a missing folder. */
export interface Reader { read(path: string): Promise<string | null>; list(dir: string): Promise<Entry[]> }

const SHEET_FILES_MAX = 32, SHEET_BYTES_MAX = 512 * 1024, SHEET_TOTAL_MAX = 2 * 1024 * 1024, ASSET_CHECKS_MAX = 300, COMPONENT_FILES_MAX = 50;

async function fileExists(reader: Reader, path: string): Promise<boolean> {
  const dir = posix.dirname(path);
  return (await reader.list(dir === "." ? "" : dir)).some(e => e.name === posix.basename(path) && e.kind === "file");
}

/** The design system folder the project's index names (`assets`, default `system`), as one safe path below the project. */
export function systemDirOf(assets: unknown): string {
  if (typeof assets !== "string") return "system";
  const rel = assets.replace(/\\/g, "/").replace(/\/+$/, "");
  return rel && rel !== "." && !rel.split("/").some(part => part === ".." || part === ".git" || part === "") ? rel : "system";
}

/** Everything the pure checks need from the project's files, read once. */
export async function prepare(reader: Reader, boardFile: string, html: string, systemDir = "system"): Promise<{ tokens: TokenSet | null; note: Finding | null; ctx: CheckContext }> {
  let tokens: TokenSet | null = null, note: Finding | null = null;
  const tokensText = await reader.read(`${systemDir}/tokens.json`);
  if (tokensText !== null) {
    try { tokens = parseTokens(JSON.parse(tokensText)); }
    catch (error) { note = { rule: "check.system", severity: "info", message: `${systemDir}/tokens.json could not be read (${error instanceof TokenError || error instanceof SyntaxError ? error.message : "invalid"}), so the rules that need the design system were skipped`.slice(0, 480) }; }
  }
  const doc = parseHtml(html);
  const { assets, stylesheets } = boardAssets(doc, boardFile);
  // The stylesheets the board links and what they import, within a total size.
  const sheets: Record<string, string> = {};
  const queue = [...new Set(stylesheets)];
  let total = 0;
  for (let at = 0; at < queue.length && Object.keys(sheets).length < SHEET_FILES_MAX && total < SHEET_TOTAL_MAX; at++) {
    const path = queue[at]!;
    const text = await reader.read(path);
    if (text === null) continue;
    sheets[path] = text.slice(0, Math.min(SHEET_BYTES_MAX, SHEET_TOTAL_MAX - total));
    total += sheets[path]!.length;
    for (const imported of sheetRefs(sheets[path]!, path).imports) if (!queue.includes(imported) && queue.length < SHEET_FILES_MAX * 2) queue.push(imported);
  }
  const wanted = new Set<string>();
  for (const a of assets) { const l = resolveLocal(a.ref, a.from); if (l && "path" in l) wanted.add(l.path); }
  for (const [path, text] of Object.entries(sheets)) for (const l of sheetRefs(text, path).files) if ("path" in l) wanted.add(l.path);
  const known = new Map<string, boolean>();
  for (const path of [...wanted].slice(0, ASSET_CHECKS_MAX)) known.set(path, await fileExists(reader, path));
  const ctx: CheckContext = { boardFile, stylesheets: sheets, exists: path => known.get(path), extra: note ? [note] : [] };
  if (tokens) {
    const entries = await reader.list(`${systemDir}/components`);
    const read = async (suffix: string) => {
      const out: string[] = [];
      for (const e of entries.filter(x => x.kind === "file" && x.name.endsWith(suffix)).slice(0, COMPONENT_FILES_MAX)) { const t = await reader.read(`${systemDir}/components/${e.name}`); if (t !== null) out.push(t.slice(0, 100_000)); }
      return out;
    };
    ctx.components = componentSignatures(await read(".css"), await read(".html"), tokens);
  }
  return { tokens, note, ctx };
}

/** What `canvas.json` says that the checks use. */
export interface IndexInfo { boardFiles: Set<string>; recorded: string | null; systemDir: string; boards: { id: string; file: string }[] }
export function readIndex(text: string | null): IndexInfo {
  let index: { boards?: { id?: unknown; file?: unknown }[]; assets?: unknown; system?: { sourceHash?: unknown } } = {};
  try { if (text !== null) index = JSON.parse(text) ?? {}; } catch { /* the host validates the index; an unreadable one has no boards here */ }
  const boards = (Array.isArray(index.boards) ? index.boards : []).filter((b): b is { id: string; file: string } => typeof b?.id === "string" && typeof b.file === "string")
    .map(b => ({ id: b.id, file: b.file.replace(/\\/g, "/") }));
  return { boardFiles: new Set(boards.map(b => b.file)), recorded: typeof index.system?.sourceHash === "string" ? index.system.sourceHash : null, systemDir: systemDirOf(index.assets), boards };
}

/** The checks of one board file, from what the project and its source hold. */
async function checkFile(project: Reader, index: IndexInfo, current: string | null, file: string, html: string, reports: readonly RenderedReport[]): Promise<{ findings: Finding[]; systemless: boolean }> {
  const { tokens, ctx } = await prepare(project, file, html, index.systemDir);
  return { findings: checkBoardReports(html, tokens, reports, { ...ctx, boardFiles: index.boardFiles, source: { recorded: index.recorded, current } }), systemless: tokens === null };
}

export interface CheckResult {
  boards: { board: string; file: string; findings: Finding[]; blocking: number; warnings: number }[];
  notes: string[];
}

/**
 * `check { project, board? }`: the deterministic checks on one board or on every board of the index. A tool call has no layout
 * report (those belong to the canvas service), so the rules that need a render say `Not verified: no renderer`; `pacer canvas
 * check` runs the whole set against the renderer.
 */
export async function check(input: { project?: unknown; board?: unknown }, host: HostClient): Promise<CheckResult> {
  const { project, source } = await projectAccess(host, input.project);
  const indexText = await project.read("canvas.json");
  if (indexText === null) throw new ToolError("the project has no canvas.json");
  try { JSON.parse(indexText); } catch { throw new ToolError("canvas.json is not valid JSON"); }
  const index = readIndex(indexText);
  if (input.board !== undefined && typeof input.board !== "string") throw new ToolError("board is the id of a board");
  const chosen = input.board === undefined ? index.boards : index.boards.filter(b => b.id === input.board);
  if (input.board !== undefined && !chosen.length) throw new ToolError(`the project has no board ${input.board}`);
  const notes: string[] = [];
  let current: string | null = null;
  if (index.recorded !== null) {
    if (source) current = await sourceHash(source);
    else notes.push("system.stale was not checked: the linked source is not available to this call");
  }
  const result: CheckResult = { boards: [], notes };
  let systemless = false;
  for (const b of chosen) {
    const html = await project.read(b.file);
    if (html === null) { result.boards.push({ board: b.id, file: b.file, findings: [{ rule: "asset.missing", severity: "block", message: `the board file ${b.file} does not exist` }], blocking: 1, warnings: 0 }); continue; }
    const done = await checkFile(project, index, current, b.file, html, []);
    systemless ||= done.systemless;
    result.boards.push({ board: b.id, file: b.file, findings: done.findings, blocking: done.findings.filter(f => f.severity === "block").length, warnings: done.findings.filter(f => f.severity === "warn").length });
  }
  if (systemless) notes.push("a board has no readable design system, so only the rules that need none were run");
  return result;
}

// ---- the `canvas.check` handler ----

/**
 * `canvas.check`: the checks of one board with the layout reports the host has. Everything is read through the trees the host
 * granted this call (`project`, `source`, `reports`, all read only). The host reports "no renderer" and "report truncated" itself,
 * so the plugin leaves those two to it and says only when a report it was given cannot be read.
 */
export async function checkForHost(params: CanvasCheckParams, host: HostClient): Promise<Finding[]> {
  if (!host.trees) throw new Error("the host granted no folders to this call");
  const roots = await host.trees.roots();
  const projectRoot = roots.find(r => r.name === "project");
  if (!projectRoot) throw new Error("the host granted no project folder to this call");
  const project = folder(host.trees, projectRoot.tree, false);
  const file = params.board.file.replace(/\\/g, "/");
  const html = await project.read(file);
  if (html === null) throw new Error("the board file could not be read");
  const index = readIndex(await project.read("canvas.json"));
  const sourceRoot = roots.find(r => r.name === "source");
  const current = index.recorded !== null && sourceRoot ? await sourceHash(folder(host.trees, sourceRoot.tree, false)) : null;
  const reportRoot = roots.find(r => r.name === "reports");
  const reports: RenderedReport[] = [];
  let unreadable = 0;
  for (const ref of params.reports) {
    const rel = reportRoot ? posix.relative(reportRoot.path.replace(/\\/g, "/"), ref.path.replace(/\\/g, "/")) : "..";
    let report = null;
    if (reportRoot && rel && !rel.startsWith("..") && !posix.isAbsolute(rel)) {
      try { const text = await folder(host.trees, reportRoot.tree, false).read(rel); report = text === null ? null : readReport(JSON.parse(text)); } catch { /* an unusable report is not one */ }
    }
    if (report) reports.push({ report, viewport: ref.viewport }); else unreadable++;
  }
  const { findings } = await checkFile(project, index, current, file, html, reports.length ? reports : [{ report: EMPTY, viewport: undefined }]);
  const own = findings.filter(f => !(f.rule === "render.unverified" && (f.message === "Not verified: no renderer" || f.message === "Not verified: report truncated")));
  if (unreadable) own.push({ rule: "render.unverified", severity: "block", message: "Not verified: layout report unreadable" });
  return own;
}

/** Stands in for the render when there is none, so the render rules find nothing in it and the host's own finding is the only "no renderer". */
const EMPTY = { v: 1 as const, board: "", hash: "", viewport: { w: 0, h: 0 }, theme: "light" as const, truncated: false, elements: [] };
