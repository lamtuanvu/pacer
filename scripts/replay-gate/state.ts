import type { Terminal } from "@xterm/headless";

/** One run of identical cells: [count, chars, width, fgMode, fg, bgMode, bg, flags]. */
export type Run = [number, string, number, number, number, number, number, number];
/** [isWrapped, runs] */
export type Row = [boolean, Run[]];

export interface GateState {
  cols: number;
  rows: number;
  cursorVisible: boolean;
  type: "normal" | "alternate";
  cursorX: number;
  cursorY: number;
  baseY: number;
  viewportY: number;
  scrollTop: number;
  scrollBottom: number;
  modes: Record<string, unknown>;
  /** The active buffer, scrollback included. */
  buffer: Row[];
}

/** Flag bits 0..8: bold, italic, dim, underline, blink, inverse, invisible, strikethrough, overline. */
export const FLAGS = ["bold", "italic", "dim", "underline", "blink", "inverse", "invisible", "strikethrough", "overline"] as const;

/**
 * DECTCEM and the DECSTBM margins are absent from xterm's public API. The oracle reads them from
 * xterm's core (pinned at 6.0.0; the oracle staleness test fails if an upgrade moves them).
 */
export function hiddenAndRegion(term: Terminal): { cursorVisible: boolean; scrollTop: number; scrollBottom: number } {
  const core = (term as unknown as { _core: { buffer: { scrollTop: number; scrollBottom: number }; coreService: { isCursorHidden: boolean } } })._core;
  return { cursorVisible: !core.coreService.isCursorHidden, scrollTop: core.buffer.scrollTop, scrollBottom: core.buffer.scrollBottom };
}

export function gateState(term: Terminal): GateState {
  const buffer = term.buffer.active;
  const rows: Row[] = [];
  for (let y = 0; y < buffer.length; y++) {
    const line = buffer.getLine(y)!;
    const runs: Run[] = [];
    let last: Run | undefined;
    for (let x = 0; x < term.cols; x++) {
      const cell = line.getCell(x)!;
      const flags = (cell.isBold() ? 1 : 0) | (cell.isItalic() ? 2 : 0) | (cell.isDim() ? 4 : 0) | (cell.isUnderline() ? 8 : 0)
        | (cell.isBlink() ? 16 : 0) | (cell.isInverse() ? 32 : 0) | (cell.isInvisible() ? 64 : 0)
        | (cell.isStrikethrough() ? 128 : 0) | (cell.isOverline() ? 256 : 0);
      const next: Run = [1, cell.getChars(), cell.getWidth(), cell.getFgColorMode(), cell.getFgColor(), cell.getBgColorMode(), cell.getBgColor(), flags];
      if (last && last.slice(1).every((value, index) => value === next[index + 1])) last[0]++;
      else { runs.push(next); last = next; }
    }
    rows.push([line.isWrapped, runs]);
  }
  const { cursorVisible, scrollTop, scrollBottom } = hiddenAndRegion(term);
  return {
    cols: term.cols, rows: term.rows, cursorVisible, type: buffer.type,
    cursorX: buffer.cursorX, cursorY: buffer.cursorY, baseY: buffer.baseY, viewportY: buffer.viewportY,
    scrollTop, scrollBottom, modes: { ...term.modes }, buffer: rows,
  };
}

/** First differing fields, for reports. Stops at `limit` entries. */
export function diffStates(expected: GateState, actual: GateState, limit = 6): { field: string; expected: unknown; actual: unknown }[] {
  const out: { field: string; expected: unknown; actual: unknown }[] = [];
  const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
  for (const key of ["cols", "rows", "cursorVisible", "type", "cursorX", "cursorY", "baseY", "viewportY", "scrollTop", "scrollBottom", "modes"] as const) {
    if (!same(expected[key], actual[key])) out.push({ field: key, expected: expected[key], actual: actual[key] });
  }
  if (expected.buffer.length !== actual.buffer.length) out.push({ field: "buffer.length", expected: expected.buffer.length, actual: actual.buffer.length });
  for (let y = 0; y < Math.min(expected.buffer.length, actual.buffer.length) && out.length < limit; y++) {
    if (!same(expected.buffer[y], actual.buffer[y])) out.push({ field: `buffer[${y}]`, expected: expected.buffer[y], actual: actual.buffer[y] });
  }
  return out.slice(0, limit);
}
