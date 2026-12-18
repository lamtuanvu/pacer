/** What the canvas says about findings, in words: counts per board, severity names, and the groups a panel lists. */
import type { BoardState } from "@pacer/view-model/wire/canvas";
import { groupFindings, type Finding, type FindingRow, type FindingSeverity } from "@pacer/view-model/canvas/finding-rows";

/** The rule pacer itself raises for a board no page could render; the message is exactly `Not verified: no renderer`. */
export const UNVERIFIED_RULE = "render.unverified";
/** The rule of the design checks for a system whose source changed. It is about the system, not the board. */
export const STALE_RULE = "system.stale";

export const SEVERITIES: readonly FindingSeverity[] = ["block", "warn", "info"];
/** Severity is a word and a glyph shape; colour only repeats it. Paths are 24 px outline glyphs: octagon, triangle, circle. */
export const SEVERITY_WORDS: Record<FindingSeverity, { label: string; tone: "bad" | "warn" | "info"; glyph: string }> = {
  block: { label: "Block", tone: "bad", glyph: "M8 3h8l5 5v8l-5 5H8l-5-5V8zM9 9l6 6M15 9l-6 6" },
  warn: { label: "Warn", tone: "warn", glyph: "M12 3l10 18H2zM12 10v5M12 18v.5" },
  info: { label: "Info", tone: "info", glyph: "M3 12a9 9 0 1 0 18 0 9 9 0 0 0-18 0M12 11v6M12 7.5v.5" },
};

/** The findings made for this board's current content. A finding of older content is no news. */
export function findingsOf(all: readonly Finding[], board: Pick<BoardState, "view" | "id" | "hash">): Finding[] {
  return all.filter(f => f.view === board.view && f.board === board.id && f.hash === board.hash);
}
/**
 * `block` counts blocking rows; `open` those the person has not overridden for this content. A row is one rule on one
 * element: when it fires in both themes it is still one (the CLI counts the same way).
 */
export interface Counts { block: number; warn: number; info: number; open: number }
export function countsOf(list: readonly Finding[]): Counts {
  const counts = { block: 0, warn: 0, info: 0, open: 0 };
  for (const f of groupFindings(list)) { counts[f.severity]++; if (f.severity === "block" && !f.overridden) counts.open++; }
  return counts;
}
export const isUnverified = (list: readonly Finding[]): boolean => list.some(f => f.rule === UNVERIFIED_RULE);

/** The count a board's header and accessible name carry, as text: "4 blocking", "1 warning", "No findings" or "Not verified". */
export interface HeaderCount { text: string; /** The count alone, for a header with no room for the words. */ short: string; tone: "bad" | "warn" | "info" | "good" | "neutral"; glyph: string }
const CHECK = "M5 12l4.5 4.5L19 7";
const LOCKED = "M5 11h14v9H5zM8 11V8a4 4 0 0 1 8 0v3";
export function headerCount(list: readonly Finding[]): HeaderCount {
  const c = countsOf(list);
  if (isUnverified(list)) return { text: "Not verified", short: "?", tone: "warn", glyph: SEVERITY_WORDS.warn.glyph };
  if (c.open) return { text: `${c.open} blocking`, short: String(c.open), tone: "bad", glyph: SEVERITY_WORDS.block.glyph };
  if (c.block) return { text: `${c.block} overridden`, short: String(c.block), tone: "warn", glyph: LOCKED };
  if (c.warn) return { text: `${c.warn} ${c.warn === 1 ? "warning" : "warnings"}`, short: String(c.warn), tone: "warn", glyph: SEVERITY_WORDS.warn.glyph };
  if (c.info) return { text: `${c.info} info`, short: String(c.info), tone: "info", glyph: SEVERITY_WORDS.info.glyph };
  return { text: "No findings", short: "", tone: "good", glyph: CHECK };
}

/** What a board's header says while no check applies to it yet: a canvas kind is offered but not turned on. */
export const NOT_CHECKED: HeaderCount = { text: "Not checked", short: "", tone: "neutral", glyph: "M5 12h14" };
/** A ready or approved board waits for its check: its status note says so. */
export const CHECKING: HeaderCount = { text: "Checking", short: "…", tone: "neutral", glyph: "M12 7v5l3 2M3 12a9 9 0 1 0 18 0 9 9 0 0 0-18 0" };

/** "4 block, 1 warn, 1 info": the groups that are not empty. */
export const countsWords = (c: Counts): string => SEVERITIES.filter(s => c[s]).map(s => `${c[s]} ${s}`).join(", ");

/** The viewport and themes a finding was made at ("phone · light, dark"), or null when it names neither. */
export const where = (f: Finding | FindingRow): string | null => {
  const themes = "themes" in f ? f.themes : f.theme ? [f.theme] : [];
  return [f.viewport, themes.join(", ")].filter(Boolean).join(" · ") || null;
};

/** What a finding row is called by assistive technology: severity, rule, message, element, and whether it is highlighted. */
export function findingLabel(f: Finding | FindingRow, highlighted: boolean): string {
  return `${SEVERITY_WORDS[f.severity].label} finding, ${f.rule}. ${f.message}${f.selector ? ` Element ${f.selector}.` : ""}${where(f) ? ` In ${where(f)!.replace(" · ", ", ")}${("themes" in f ? f.themes.length : f.theme ? 1 : 0) ? " theme" : ""}${"themes" in f && f.themes.length > 1 ? "s" : ""}.` : ""}${f.overridden ? " Overridden." : ""}${highlighted ? " Highlighted on the board." : ""}`;
}

/** Why Ready is held, and what the person's override does, for `n` open block findings. */
export const blockingWords = (n: number): string => `${n} blocking ${n === 1 ? "finding is" : "findings are"} open`;

/** The scan's note for a ready board that waits for its check (`CHECKING_NOTE` in src/canvas/scan.ts, which the browser bundle cannot import: a test keeps them equal). */
export const isCheckingNote = (note: string | undefined): boolean => !!note && note.startsWith("checking:");
