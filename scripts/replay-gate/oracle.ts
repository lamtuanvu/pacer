import { Terminal } from "@xterm/headless";
import { Screen } from "../../src/session/screen";
import { loadGateCorpus, segments, type GateStream } from "./corpus";
import { gateState, type GateState } from "./state";

export const oraclePath = new URL("../../test/fixtures/sessions/replay-oracle.json", import.meta.url);
export const widthsPath = new URL("../../test/fixtures/sessions/xterm-unicode-v6-widths.json", import.meta.url);

/** What the host answers for OSC 10/11 queries (src/session/host.ts). */
export const oscReply = (code: 10 | 11) => `\x1b]${code};rgb:${code === 10 ? "ffff/ffff/ffff" : "0000/0000/0000"}\x1b\\`;

export interface OracleEntry {
  id: string; state: GateState; replayBase64: string; repliesBase64: string[];
  plainCursor: string; plainViewport: string; continuationState: GateState | null;
  /** xterm restoring this TS checkpoint: what a faithful native restore of an old recording must give. */
  restoredState: GateState;
}
const write = (term: Terminal, bytes: Uint8Array) => new Promise<void>(resolve => term.write(bytes, resolve));

/** xterm.js 6.0.0 throws from its write timer on some inputs; that must fail the stream, not hang the gate. */
export class OracleCrash extends Error {}
export async function guarded<T>(run: () => Promise<T>): Promise<T> {
  let crash!: (error: unknown) => void;
  const crashed = new Promise<never>((_, reject) => { crash = reject; });
  const handler = (error: unknown) => crash(new OracleCrash(String(error).split("\n")[0]));
  process.on("uncaughtException", handler);
  try { return await Promise.race([run(), crashed]); } finally { process.off("uncaughtException", handler); }
}

/** A fresh headless terminal configured like the host's and the app's. */
export function freshTerminal(cols: number, rows: number) { return new Terminal({ cols, rows, scrollback: 5000, allowProposedApi: true }); }

export function xtermReference(stream: GateStream, chunks?: number[]) { return guarded(() => xtermReferenceUnguarded(stream, chunks)); }
async function xtermReferenceUnguarded(stream: GateStream, chunks?: number[]): Promise<OracleEntry & { finalCols: number; finalRows: number }> {
  const screen = new Screen(stream.cols, stream.rows);
  const replies: string[] = [];
  screen.term.onData(reply => replies.push(reply));
  for (const code of [10, 11] as const) screen.term.parser.registerOscHandler(code, body => {
    if (body !== "?") return false;
    replies.push(oscReply(code)); return true;
  });
  try {
    // Queue every chunk and wait once: awaiting each write costs a timer tick per chunk. A resize must see all prior output.
    let pending: Promise<void> = Promise.resolve();
    for (const part of segments(chunks ? { ...stream, chunkSizes: chunks } : stream)) {
      if (part.bytes.length) pending = write(screen.term, part.bytes);
      if (part.resize) { await pending; screen.resize(part.resize.cols, part.resize.rows); }
    }
    await pending;
    const state = gateState(screen.term);
    const replay = screen.snapshot().screenAnsi;
    const plainCursor = screen.plain(false), plainViewport = screen.plain(true);
    let continuationState: GateState | null = null;
    if (stream.continuation) { await write(screen.term, stream.continuation); continuationState = gateState(screen.term); }
    return { id: stream.id, state, replayBase64: Buffer.from(replay).toString("base64"), repliesBase64: replies.map(r => Buffer.from(r).toString("base64")),
      plainCursor, plainViewport, continuationState, restoredState: await xtermRestore(screen.term.cols, screen.term.rows, Buffer.from(replay)), finalCols: screen.term.cols, finalRows: screen.term.rows };
  } finally { screen.dispose(); }
}

/** Restore `replay` into a fresh xterm, then write `continuation`. */
export function xtermRestore(cols: number, rows: number, replay: Uint8Array, continuation?: Uint8Array | null): Promise<GateState> { return guarded(() => restoreUnguarded(cols, rows, replay, continuation)); }
async function restoreUnguarded(cols: number, rows: number, replay: Uint8Array, continuation?: Uint8Array | null): Promise<GateState> {
  const term = freshTerminal(cols, rows);
  try {
    await write(term, replay);
    if (continuation) await write(term, continuation);
    return gateState(term);
  } finally { term.dispose(); }
}

/** [start, end, width] for every code point whose xterm UnicodeV6 width is not 1. */
export function xtermWidths(): [number, number, number][] {
  const term = freshTerminal(4, 2);
  try {
    const service = (term as unknown as { _core: { unicodeService: { wcwidth(cp: number): number; activeVersion: string } } })._core.unicodeService;
    if (service.activeVersion !== "6") throw new Error(`xterm Unicode version is ${service.activeVersion}, not 6`);
    const ranges: [number, number, number][] = [];
    for (let cp = 0; cp <= 0x10ffff; cp++) {
      if (cp >= 0xd800 && cp <= 0xdfff) continue;
      const width = service.wcwidth(cp);
      if (width === 1) continue;
      const last = ranges.at(-1);
      if (last && last[2] === width && last[1] === cp - 1) last[1] = cp; else ranges.push([cp, cp, width]);
    }
    return ranges;
  } finally { term.dispose(); }
}

export async function buildOracle() {
  const corpus = await loadGateCorpus(0);
  const entries: OracleEntry[] = [];
  for (const stream of corpus.streams) {
    const { finalCols: _c, finalRows: _r, ...entry } = await xtermReference(stream);
    entries.push(entry);
  }
  const oracle = { schema: 2, xterm: "6.0.0", serialize: "0.14.0", corpusSha256: corpus.sha256, entries };
  const widths = { schema: 1, unicode: "6", ranges: xtermWidths() };
  return { oracle, widths };
}

if (import.meta.main) {
  const { oracle, widths } = await buildOracle();
  const oracleText = JSON.stringify(oracle) + "\n", widthsText = JSON.stringify(widths) + "\n";
  if (process.argv.includes("--write")) {
    await Bun.write(oraclePath, oracleText); await Bun.write(widthsPath, widthsText);
    console.log(`wrote ${oracle.entries.length} oracle entries (${oracleText.length} bytes) and ${widths.ranges.length} width ranges`);
  } else if (process.argv.includes("--check")) {
    if (await Bun.file(oraclePath).text() !== oracleText || await Bun.file(widthsPath).text() !== widthsText) { console.error("the xterm oracle is stale; run oracle.ts --write"); process.exit(1); }
  } else console.log(JSON.stringify({ entries: oracle.entries.length, widths: widths.ranges.length }));
}
