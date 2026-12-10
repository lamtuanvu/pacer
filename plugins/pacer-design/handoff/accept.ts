import type { Report } from "../checks/types";

/** One measurable expectation of a built screen: where to find an element, what it says, and how it looks. */
export interface AcceptPoint {
  key: string;
  selector: string;
  /** The text snippet of the board, or `"any"` when the text is dynamic: then only structure and style are compared. */
  text: string | "any";
  /** The text is dynamic (dates, counts): only structure and style are compared. A literal text of "any" has no such flag. */
  dynamic?: true;
  expect: { color?: string; background?: string; fontFamily?: string; fontSize?: number; fontWeight?: number; lineHeight?: number; radius?: number[]; padding?: number[]; gap?: number; width?: number; height?: number };
  /** The design tokens the expected values equal, such as `color.primary` or `radius.8`. */
  tokens: string[];
  /** Where the element is on the board, in page pixels: the verify result outlines it in the board's picture. */
  rect?: { x: number; y: number; w: number; h: number };
  /** The element's tag, a second way to find it when its selector no longer matches. */
  tag?: string;
  /** The element's role when it has one: a control rebuilt with another tag is still found by it. */
  role?: string;
  /** What to call the element for a person, such as `button "Sign up"` or `textbox in label "Email"`; never compared. */
  label?: string;
}
export interface AcceptFile { v: 1; board: string; hash: string; viewport: { w: number; h: number }; theme: "light" | "dark"; points: AcceptPoint[] }

export const acceptFile = (input: { board: string; hash: string; viewport: Report["viewport"]; theme: Report["theme"]; points: AcceptPoint[] }): AcceptFile => ({ v: 1, ...input });

/** The handoff no longer describes the board: the board's content hash is not the one it was written for. */
export const staleBy = (accept: Pick<AcceptFile, "hash">, boardHash: string): boolean => accept.hash !== boardHash;

const isRecord = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);

/** An acceptance file as written, or null when the text is not one. */
export function parseAccept(text: string): AcceptFile | null {
  let raw: unknown;
  try { raw = JSON.parse(text); } catch { return null; }
  if (!isRecord(raw) || raw.v !== 1 || typeof raw.board !== "string" || typeof raw.hash !== "string" || !Array.isArray(raw.points)) return null;
  if (!isRecord(raw.viewport) || typeof raw.viewport.w !== "number" || typeof raw.viewport.h !== "number" || (raw.theme !== "light" && raw.theme !== "dark")) return null;
  const points = raw.points.filter((p): p is AcceptPoint => isRecord(p) && typeof p.key === "string" && typeof p.selector === "string" && typeof p.text === "string" && isRecord(p.expect) && Array.isArray(p.tokens));
  if (points.length !== raw.points.length) return null;
  return raw as unknown as AcceptFile;
}
