// Claude Design exports (canvas.json version 3). pacer reads them, never writes them: a v3 index
// converts to the in-memory v1 shape with `format: "claude-design"`, so boards show and previews
// serve, and every write to such a folder is refused (writeProjectIndex, currentIndex). An editable
// copy is made by canvas.project.open with mode "import", which writes a v1 canvas.json.
//
// The v3 shape: { v: 3, title, boards: { "<File>.dc.html": { x, y, w, h, title, ... } }, order: [files],
// attachments, notes, pages, designSystems, ... }. Fields pacer does not use are ignored.
import { canvasIndexSchema, type BoardEntry, type CanvasIndex } from "./schema";

export const EXPORT_FORMAT = "claude-design";
export const EXPORT_VERSION = 3;
/** The canvas.json version pacer edits. */
export const EDITS_VERSION = 1;
const UNTITLED = "Claude Design export";
/** Where a Claude Design export keeps its design system's files. */
const EXPORT_ASSETS = "ds";
const BOARD_ID = /^[a-z0-9][a-z0-9-]{0,63}$/;
const ID_MAX = 64;

export const READ_ONLY_REFUSAL = "This project is a read-only Claude Design export. Import a copy to change it.";
export const READ_ONLY_HINT = "pacer canvas open <path> --import";

const isRecord = (v: unknown): v is Record<string, unknown> => !!v && typeof v === "object" && !Array.isArray(v);

/** A board id from its file name: `TopBar.dc.html` is `top-bar`. Not unique; `convertExportV3` numbers repeats. */
export function boardIdFromFile(file: string): string {
  const stem = file.replace(/\\/g, "/").replace(/\.dc\.html$/i, "").replace(/\.html$/i, "");
  const kebab = stem
    .replace(/([a-z0-9])([A-Z])/g, "$1-$2")
    .replace(/([A-Z]+)([A-Z][a-z])/g, "$1-$2")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, ID_MAX)
    .replace(/-+$/, "");
  return BOARD_ID.test(kebab) ? kebab : "board";
}

function uniqueId(base: string, taken: Set<string>): string {
  if (!taken.has(base)) return base;
  for (let n = 2; ; n++) {
    const suffix = `-${n}`;
    const id = `${base.slice(0, ID_MAX - suffix.length).replace(/-+$/, "")}${suffix}`;
    if (!taken.has(id)) return id;
  }
}

const finite = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v);

/** Converts a parsed v3 index to the v1 shape pacer reads. Plain messages on a malformed one. */
export function convertExportV3(raw: Record<string, unknown>): { ok: true; index: CanvasIndex } | { ok: false; error: string } {
  const fail = (error: string) => ({ ok: false as const, error: `Claude Design export: ${error}` });
  if (!isRecord(raw.boards)) return fail("boards must be a map of board file names to boards");
  const boards = raw.boards;
  const order = Array.isArray(raw.order) ? raw.order.filter((f): f is string => typeof f === "string" && Object.hasOwn(boards, f)) : [];
  const files = [...new Set([...order, ...Object.keys(boards)])];
  const taken = new Set<string>();
  const entries: BoardEntry[] = [];
  for (const file of files) {
    const b = boards[file];
    if (!isRecord(b)) return fail(`board ${file} must be an object`);
    if (!finite(b.x) || !finite(b.y)) return fail(`board ${file} needs numeric x and y`);
    if (!finite(b.w) || !finite(b.h) || b.w <= 0 || b.h <= 0) return fail(`board ${file} needs a positive width and height`);
    const id = uniqueId(boardIdFromFile(file), taken);
    taken.add(id);
    const title = typeof b.title === "string" && b.title.trim() ? b.title : file.replace(/\.dc\.html$|\.html$/i, "");
    entries.push({ id, file, title, x: b.x, y: b.y, w: b.w, h: b.h, status: "draft" });
  }
  const name = typeof raw.title === "string" && raw.title.trim() ? raw.title.trim() : UNTITLED;
  // The same board rules as a v1 index: relative .html files with no `..` segment.
  // Boards load their design system from ds/: it is the shared assets folder, so previews serve it and exports copy it.
  const checked = canvasIndexSchema.safeParse({ v: 1, name, boards: entries, assets: EXPORT_ASSETS });
  if (!checked.success) {
    const issue = checked.error.issues[0];
    const at = issue?.path[0] === "boards" && typeof issue.path[1] === "number" ? entries[issue.path[1]]?.file : undefined;
    return fail(`${at ? `board ${at}: ` : ""}${issue?.message ?? "invalid board"}`);
  }
  return { ok: true, index: { ...checked.data, format: EXPORT_FORMAT } };
}
