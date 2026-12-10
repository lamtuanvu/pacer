// Whether a project folder is a Claude Design export, read from its canvas.json on disk, and the refusal of every write to one.
// Kept apart from export-v3.ts, which converts an index and is also bundled into the app: this module reads files.
import { CoreError } from "../core/errors";
import { closeSync, openSync, readSync } from "node:fs";
import { join } from "node:path";
import { readBoardFile } from "./files";
import { convertExportV3, EXPORT_FORMAT, EXPORT_VERSION, READ_ONLY_HINT, READ_ONLY_REFUSAL } from "./export-v3";

const isRecord = (v: unknown): v is Record<string, unknown> => !!v && typeof v === "object" && !Array.isArray(v);
const UNTITLED = "Claude Design export";

export interface ExportInfo {
  format: typeof EXPORT_FORMAT;
  version: typeof EXPORT_VERSION;
  title: string;
  /** The boards of the converted index, or null when the export cannot be read. */
  boards: number | null;
}

/**
 * Whether a project folder's canvas.json is a Claude Design export (version 3), read from disk. A missing,
 * unreadable or other-version index is not one. A malformed v3 index still is: it must never be written.
 */
/** The first bytes of canvas.json name version 3: how an export too large or too broken to parse is still known for one. */
function looksLikeExport(root: string): boolean {
  let fd: number | null = null;
  try {
    fd = openSync(join(root, "canvas.json"), "r");
    const head = Buffer.alloc(4096);
    const n = readSync(fd, head, 0, head.length, 0);
    return /"v"\s*:\s*3(?![0-9.])/.test(head.subarray(0, n).toString("utf8"));
  } catch { return false; } finally { if (fd !== null) closeSync(fd); }
}
const unreadable = (): ExportInfo => ({ format: EXPORT_FORMAT, version: EXPORT_VERSION, title: UNTITLED, boards: null });

export function readExportInfo(root: string): ExportInfo | null {
  let raw: unknown;
  try {
    const read = readBoardFile(root, "canvas.json");
    if ("tooLarge" in read) return looksLikeExport(root) ? unreadable() : null;
    raw = JSON.parse(new TextDecoder().decode(read.bytes));
  } catch {
    // Not JSON (or gone): still an export when its first bytes say version 3, so nothing writes over it.
    return looksLikeExport(root) ? unreadable() : null;
  }
  if (!isRecord(raw) || raw.v !== EXPORT_VERSION) return null;
  const converted = convertExportV3(raw);
  const title = converted.ok ? converted.index.name : typeof raw.title === "string" && raw.title.trim() ? raw.title.trim() : UNTITLED;
  return { format: EXPORT_FORMAT, version: EXPORT_VERSION, title, boards: converted.ok ? converted.index.boards.length : null };
}

/** Refuses a write to a project folder whose canvas.json is a Claude Design export. */
export function assertNotExport(root: string): void {
  if (readExportInfo(root)) throw new CoreError("not_allowed", READ_ONLY_REFUSAL, READ_ONLY_HINT);
}
