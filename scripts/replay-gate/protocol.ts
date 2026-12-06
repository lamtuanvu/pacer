import type { GateState } from "./state";

/** A driver is an executable that reads one DriverInput JSON document on stdin and writes one DriverOutput on stdout. */
export interface DriverStream {
  id: string; cols: number; rows: number; dataBase64: string; chunkSizes: number[];
  continuationBase64: string | null; resizes: { at: number; cols: number; rows: number }[]; queries: boolean;
}
export interface DriverInput {
  schema: 2; corpusSha256: string; scrollback: 5000;
  streams: DriverStream[];
  /** TS-produced screenAnsi checkpoints, so a native restore of an old recording can be compared. */
  checkpoints: { id: string; cols: number; rows: number; ansiBase64: string }[];
  /** Ask for the width table. */
  widths: boolean;
}
export const ENGINES = ["vt100", "alacritty", "wezterm", "vt100-layer", "pacer-screen", "xterm-reference"] as const;
export type Engine = typeof ENGINES[number];
export interface DriverEntry {
  id: string; state: GateState; replayBase64: string; repliesBase64: string[];
  plainCursor: string; plainViewport: string;
  /** native restore(own replay) */
  selfRoundtripState: GateState;
  /** native restore(own replay) + continuation */
  continuationState: GateState | null;
}
export interface DriverOutput {
  schema: 2; engine: Engine; version: string; corpusSha256: string;
  entries: DriverEntry[];
  /** native restore(TS checkpoint) */
  checkpoints: { id: string; state: GateState }[];
  /** [start, end, width] for every width other than 1, U+0000..U+10FFFF minus surrogates */
  widths: [number, number, number][] | null;
}

export const MAX_ENTRY_BYTES = 16 * 1024 * 1024;
const canonical = (value: unknown): value is string => typeof value === "string" && value.length <= MAX_ENTRY_BYTES * 2
  && Buffer.from(value, "base64").toString("base64") === value;
const fail = (message: string): never => { throw new Error(`Driver output refused: ${message}`); };

function checkState(value: unknown, where: string): void {
  const state = value as Partial<GateState> | null;
  if (!state || typeof state !== "object" || !Number.isSafeInteger(state.cols) || !Number.isSafeInteger(state.rows)
    || typeof state.cursorVisible !== "boolean" || (state.type !== "normal" && state.type !== "alternate")
    || !Array.isArray(state.buffer) || typeof state.modes !== "object" || state.modes === null) fail(`${where} is not a state`);
  for (const key of ["cursorX", "cursorY", "baseY", "viewportY", "scrollTop", "scrollBottom"] as const) {
    if (!Number.isSafeInteger(state![key])) fail(`${where}.${key} is not an integer`);
  }
}

export function parseDriverOutput(value: unknown, input: DriverInput): DriverOutput {
  const output = value as DriverOutput | null;
  if (!output || typeof output !== "object" || output.schema !== 2) return fail("schema must be 2");
  if (!ENGINES.includes(output.engine)) fail("unknown engine");
  if (typeof output.version !== "string" || !output.version) fail("version is required");
  if (output.corpusSha256 !== input.corpusSha256) fail("corpus digest differs from the input");
  if (!Array.isArray(output.entries) || output.entries.length !== input.streams.length) fail("exactly one entry per stream is required");
  const known = new Map(input.streams.map(stream => [stream.id, stream]));
  const seen = new Set<string>();
  for (const entry of output.entries) {
    if (!entry || typeof entry.id !== "string" || !known.has(entry.id) || seen.has(entry.id)) fail(`entry id ${String(entry?.id)} is unknown or duplicated`);
    seen.add(entry.id);
    const stream = known.get(entry.id)!;
    if (!canonical(entry.replayBase64) || Buffer.byteLength(entry.replayBase64, "base64") > MAX_ENTRY_BYTES) fail(`${entry.id}.replayBase64 is not canonical base64 within the size limit`);
    if (!Array.isArray(entry.repliesBase64) || !entry.repliesBase64.every(canonical)) fail(`${entry.id}.repliesBase64 is malformed`);
    if (typeof entry.plainCursor !== "string" || typeof entry.plainViewport !== "string") fail(`${entry.id} plain text is missing`);
    checkState(entry.state, `${entry.id}.state`);
    checkState(entry.selfRoundtripState, `${entry.id}.selfRoundtripState`);
    if (stream.continuationBase64 === null) { if (entry.continuationState !== null) fail(`${entry.id} has a continuation state but no continuation`); }
    else checkState(entry.continuationState, `${entry.id}.continuationState`);
  }
  if (!Array.isArray(output.checkpoints) || output.checkpoints.length !== input.checkpoints.length) fail("exactly one checkpoint state per checkpoint is required");
  const checkpointIds = new Set(input.checkpoints.map(checkpoint => checkpoint.id));
  const seenCheckpoints = new Set<string>();
  for (const checkpoint of output.checkpoints) {
    if (!checkpointIds.has(checkpoint?.id) || seenCheckpoints.has(checkpoint.id)) fail(`checkpoint id ${String(checkpoint?.id)} is unknown or duplicated`);
    seenCheckpoints.add(checkpoint.id);
    checkState(checkpoint.state, `${checkpoint.id}.state`);
  }
  if (input.widths) {
    if (!Array.isArray(output.widths) || !output.widths.every(row => Array.isArray(row) && row.length === 3 && row.every(Number.isSafeInteger))) fail("widths were requested but are missing or malformed");
  } else if (output.widths !== null) fail("widths were not requested");
  return output;
}
