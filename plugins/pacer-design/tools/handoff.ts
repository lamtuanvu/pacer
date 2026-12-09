import { createHash } from "node:crypto";
import type { HostClient } from "@pacer/plugin";
import { readReport } from "../checks";
import type { Report } from "../checks/types";
import { acceptFile } from "../handoff/accept";
import { briefMarkdown } from "../handoff/brief";
import { selectPoints } from "../handoff/select";
import { emptyTokens, parseTokens, TokenError, type TokenSet } from "../system/tokens";
import { folder, projectAccess, ToolError, type Folder } from "./access";
import { readIndex } from "./check";

const BOARD_ID = /^[a-z0-9][a-z0-9-]{0,63}$/;
const WIDTHS = { phone: 375, tablet: 768, desktop: 1440 } as const;
const REPORT_FILES_MAX = 64, COMPONENTS_MAX = 50, BOARDS_MAX = 12;

export interface HandoffResult {
  written: string[];
  /** With `write: false`: the files the handoff would write, for a caller that commits them elsewhere (a build run's branch). */
  files?: { path: string; text: string }[];
  boards: { board: string; hash: string; points: number; verify: boolean }[];
  notes: string[];
}
interface Entry { id: string; file: string; title: string; status: string; viewport?: keyof typeof WIDTHS }

/** The board entries of canvas.json with the fields a brief needs. */
function entriesOf(text: string): Entry[] {
  let raw: { boards?: unknown[] };
  try { raw = JSON.parse(text) ?? {}; } catch { throw new ToolError("canvas.json is not valid JSON"); }
  const rec = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null;
  return (Array.isArray(raw.boards) ? raw.boards : []).filter(rec).filter(b => typeof b.id === "string" && typeof b.file === "string").map(b => ({
    id: b.id as string, file: (b.file as string).replace(/\\/g, "/"), title: typeof b.title === "string" ? b.title : (b.id as string), status: typeof b.status === "string" ? b.status : "draft",
    ...(typeof b.viewport === "string" && b.viewport in WIDTHS ? { viewport: b.viewport as keyof typeof WIDTHS } : {}),
  }));
}

/** The reports the host granted, if it granted a `reports` folder. */
async function grantedReports(host: HostClient): Promise<Report[] | null> {
  const root = (await host.trees!.roots()).find(r => r.name === "reports");
  if (!root) return null;
  const dir = folder(host.trees!, root.tree, false);
  const out: Report[] = [];
  for (const e of (await dir.list("")).filter(x => x.kind === "file" && x.name.endsWith(".json")).slice(0, REPORT_FILES_MAX)) {
    try { const text = await dir.read(e.name); const r = text === null ? null : readReport(JSON.parse(text)); if (r && !r.truncated) out.push(r); } catch { /* not a report */ }
  }
  return out;
}

/** The report for this board content: at the board's viewport width when there is one, light before dark, then the widest. */
function pickReport(reports: readonly Report[], board: string, hash: string, width: number | undefined): Report | null {
  const mine = reports.filter(r => r.board === board && r.hash === hash);
  const score = (r: Report) => (width !== undefined && r.viewport.w === width ? 0 : 2) + (r.theme === "light" ? 0 : 1);
  return [...mine].sort((a, b) => score(a) - score(b) || b.viewport.w - a.viewport.w)[0] ?? null;
}

/** The service's approval records for this project: approved content hash by board id, or null when none were granted. */
async function grantedApprovals(host: HostClient): Promise<Map<string, string> | null> {
  const root = (await host.trees!.roots()).find(r => r.name === "approvals");
  if (!root) return null;
  try {
    const text = await folder(host.trees!, root.tree, false).read("approvals.json");
    const raw = text === null ? null : JSON.parse(text) as { v?: unknown; approvals?: unknown };
    if (!raw || raw.v !== 1 || typeof raw.approvals !== "object" || raw.approvals === null) return null;
    return new Map(Object.entries(raw.approvals).filter((kv): kv is [string, string] => typeof kv[1] === "string"));
  } catch { return null; }
}

const hashOf = (bytes: Uint8Array) => createHash("sha256").update(bytes).digest("hex");

async function tokensOf(project: Folder, dir: string, notes: string[]): Promise<TokenSet> {
  const text = await project.read(`${dir}/tokens.json`);
  if (text === null) { notes.push("the project has no design system, so no token is named in the brief"); return emptyTokens(); }
  try { return parseTokens(JSON.parse(text)); }
  catch (error) { notes.push(`${dir}/tokens.json could not be read (${error instanceof TokenError || error instanceof SyntaxError ? error.message : "invalid"}), so no token is named in the brief`); return emptyTokens(); }
}

/**
 * `handoff { project, boards? }`: a build brief and acceptance points for boards a person approved. Deterministic: no clock, no model,
 * no network. The layout reports (`reports`) and the approval records (`approvals`) are folders the host granted for this call;
 * the tool never asks for a render itself.
 */
export async function handoff(input: { project?: unknown; boards?: unknown; board?: unknown; write?: unknown }, host: HostClient): Promise<HandoffResult> {
  if (input.board !== undefined) throw new ToolError("handoff takes boards (a list of board ids), not board");
  if (input.write !== undefined && typeof input.write !== "boolean") throw new ToolError("write is true or false");
  const write = input.write !== false;
  if (input.boards !== undefined && (!Array.isArray(input.boards) || input.boards.some(b => typeof b !== "string"))) throw new ToolError("boards is a list of board ids");
  if (Array.isArray(input.boards) && !input.boards.length) throw new ToolError("boards names at least one board; leave it out for every approved board");
  const { project } = await projectAccess(host, input.project);
  const indexText = await project.read("canvas.json");
  if (indexText === null) throw new ToolError("the project has no canvas.json");
  const entries = entriesOf(indexText), info = readIndex(indexText);
  const seen = new Set<string>();
  for (const e of entries) { if (seen.has(e.id)) throw new ToolError(`canvas.json lists board ${e.id} more than once`); seen.add(e.id); }
  const wanted = input.boards as string[] | undefined;
  if (wanted && wanted.length > BOARDS_MAX) throw new ToolError(`a handoff covers at most ${BOARDS_MAX} boards; name fewer with boards (--boards a,b)`);
  for (const id of wanted ?? []) if (!seen.has(id)) throw new ToolError(`the project has no board ${id}`);
  const approvals = await grantedApprovals(host);
  if (approvals === null) throw new ToolError("not_allowed: this call was granted no approval records of the service, so no board can be shown to be approved");
  // Each board is read and hashed once. The approval, the report, accept.json and the brief all rest on that one hash.
  const hashes = new Map<string, string>();
  for (const e of entries) {
    if (wanted && !wanted.includes(e.id)) continue;
    const bytes = await project.readBytes(e.file);
    if (bytes !== null) hashes.set(e.id, hashOf(bytes));
  }
  // A board is approved when the person approved the content it has now. What canvas.json says is the agent's word.
  const approved = (e: Entry) => hashes.has(e.id) && approvals.get(e.id) === hashes.get(e.id);
  for (const id of wanted ?? []) {
    const e = entries.find(x => x.id === id)!;
    if (!hashes.has(id)) throw new ToolError(`the board file ${e.file} does not exist`);
    if (!approved(e)) throw new ToolError(`not_allowed: board ${id} has no person's approval for its current content (canvas.json says ${e.status}); only boards a person approved can be handed off`);
  }
  const chosen = entries.filter(e => (wanted ? wanted.includes(e.id) : approved(e)));
  if (chosen.length > BOARDS_MAX) throw new ToolError(`${chosen.length} approved boards would be handed off, and one call covers at most ${BOARDS_MAX}: name up to ${BOARDS_MAX} of them with boards (--boards a,b)`);
  if (!chosen.length) throw new ToolError("not_allowed: the project has no board a person approved, so there is nothing to hand off");

  const notes: string[] = [], reports = await grantedReports(host);
  const tokens = await tokensOf(project, info.systemDir, notes);
  const components = (await project.list(`${info.systemDir}/components`)).filter(e => e.kind === "file" && e.name.endsWith(".html")).map(e => e.name.slice(0, -5)).sort().slice(0, COMPONENTS_MAX);
  const rawName = (JSON.parse(indexText) as { name?: unknown }).name;
  const name = typeof rawName === "string" ? rawName : "project";

  const plan: { entry: Entry; report: Report; hash: string }[] = [];
  for (const entry of chosen) {
    if (!BOARD_ID.test(entry.id)) throw new ToolError(`board id ${JSON.stringify(entry.id)} cannot name a handoff file`);
    const hash = hashes.get(entry.id)!;
    const report = reports === null ? null : pickReport(reports, entry.id, hash, entry.viewport ? WIDTHS[entry.viewport] : undefined);
    if (!report) throw new ToolError(`no_renderer: there is no current layout report of board ${entry.id}${reports === null ? " (this call was granted none)" : ""}. Render it first: open the project's canvas in pacer (a page must show it), run \`pacer canvas check ${String(input.project)} --board ${entry.id}\` (MCP canvas_check_run with board; it renders the board in both themes), then run handoff again`);
    plan.push({ entry, report, hash });
  }
  // Every board has its report: write them together, or hand them back unwritten.
  const result: HandoffResult = { written: [], ...(write ? {} : { files: [] }), boards: [], notes };
  for (const { entry, report, hash } of plan) {
    const accept = acceptFile({ board: entry.id, hash, viewport: report.viewport, theme: report.theme, points: selectPoints(report, tokens, undefined, components) });
    const md = briefMarkdown({ name }, entry, accept, { rulesPath: `${info.systemDir}/RULES.md`, tokensPath: `${info.systemDir}/tokens.json` }, components);
    const files = [{ path: `handoff/${entry.id}.md`, text: md }, { path: `handoff/${entry.id}.accept.json`, text: `${JSON.stringify(accept, null, 2)}\n` }];
    for (const f of files) {
      if (write) { await project.write(f.path, f.text); result.written.push(f.path); } else result.files!.push(f);
    }
    result.boards.push({ board: entry.id, hash, points: accept.points.length, verify: true });
  }
  return result;
}
