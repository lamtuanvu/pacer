// What the canvas shows of a board's handoff (phase 5): the acceptance file a handoff wrote next to the board, read as a file.
// The core reads only the few fields it shows (the board's content hash it was written for, its size and number of points); it
// names no kind, plugin or tool. A file that is not one is no handoff.
import { statSync } from "node:fs";
import { resolveInProject, readBoardFile } from "./files";

/** The handoff of a board: `stale` once the board's content is not the one the handoff was written for. */
export interface HandoffSummary {
  at: number; points: number; viewport: { w: number; h: number }; theme: "light" | "dark"; stale: boolean;
  /** The task view whose folder holds it, when the base view's folder has none (a build run's handoff is on its branch only). */
  from?: string;
}

/** The acceptance file of a board, relative to the project folder. */
export const handoffFile = (board: string): string => `handoff/${board}.accept.json`;

/** What the acceptance file says, kept by path until the file's time or size changes: a scan runs on every board event and must not parse a file of up to 4 MB again each time. */
type Parsed = { at: number; hash: string; points: number; viewport: { w: number; h: number }; theme: "light" | "dark" } | null;
const parsed = new Map<string, { stamp: string; value: Parsed }>();
const PARSED_MAX = 500;

/** The board's handoff in a folder, or null when there is none or the file is not a handoff. `hash` is the board's content now (null: unknown, so stale). */
export function readHandoff(root: string, board: string, hash: string | null): HandoffSummary | null {
  let path: string, stamp: string, at: number;
  try {
    path = resolveInProject(root, handoffFile(board));
    const st = statSync(path);
    at = Math.round(st.mtimeMs); stamp = `${st.mtimeMs}:${st.size}`;
  } catch { return null; }
  let hit = parsed.get(path);
  if (hit?.stamp !== stamp) {
    let value: Parsed = null;
    try {
      const read = readBoardFile(root, handoffFile(board), 4 * 1024 * 1024);
      if (!("tooLarge" in read)) {
        const raw = JSON.parse(new TextDecoder().decode(read.bytes)) as Record<string, unknown>, vp = raw.viewport as Record<string, unknown> | undefined;
        if (raw.v === 1 && raw.board === board && typeof raw.hash === "string" && Array.isArray(raw.points) && vp && typeof vp.w === "number" && typeof vp.h === "number" && (raw.theme === "light" || raw.theme === "dark"))
          value = { at, hash: raw.hash, points: raw.points.length, viewport: { w: vp.w, h: vp.h }, theme: raw.theme };
      }
    } catch { value = null; }
    if (parsed.size >= PARSED_MAX) parsed.clear();
    hit = { stamp, value };
    parsed.set(path, hit);
  }
  const v = hit.value;
  return v ? { at: v.at, points: v.points, viewport: v.viewport, theme: v.theme, stale: v.hash !== hash } : null;
}
