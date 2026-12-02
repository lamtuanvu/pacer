import { expect, test } from "bun:test";
import { parseDriverOutput, type DriverInput } from "./protocol";

const input: DriverInput = {
  schema: 2, corpusSha256: "a".repeat(64), scrollback: 5000, widths: false, checkpoints: [{ id: "c", cols: 4, rows: 2, ansiBase64: "" }],
  streams: [{ id: "s", cols: 4, rows: 2, dataBase64: "", chunkSizes: [1], continuationBase64: null, resizes: [], queries: false }],
};
const state = { cols: 4, rows: 2, cursorVisible: true, type: "normal", cursorX: 0, cursorY: 0, baseY: 0, viewportY: 0, scrollTop: 0, scrollBottom: 1, modes: {}, buffer: [] };
const entry = { id: "s", state, replayBase64: "", repliesBase64: [], plainCursor: "", plainViewport: "", selfRoundtripState: state, continuationState: null };
const ok = { schema: 2, engine: "pacer-screen", version: "0", corpusSha256: "a".repeat(64), widths: null, checkpoints: [{ id: "c", state }], entries: [entry] };

test("accepts exactly one entry per stream", () => { expect(parseDriverOutput(ok, input).entries).toHaveLength(1); });

const refused: [string, unknown, DriverInput?][] = [
  ["a wrong schema", { ...ok, schema: 1 }],
  ["an unknown engine", { ...ok, engine: "other" }],
  ["a wrong digest", { ...ok, corpusSha256: "b".repeat(64) }],
  ["a missing entry", { ...ok, entries: [] }],
  ["a duplicate entry", { ...ok, entries: [entry, entry] }],
  ["an unknown entry id", { ...ok, entries: [{ ...entry, id: "t" }] }],
  ["non-canonical base64", { ...ok, entries: [{ ...entry, replayBase64: "YQ" }] }],
  ["a malformed reply", { ...ok, entries: [{ ...entry, repliesBase64: ["YQ"] }] }],
  ["an entry without a state", { ...ok, entries: [{ ...entry, state: null }] }],
  ["a continuation state without a continuation", { ...ok, entries: [{ ...entry, continuationState: state }] }],
  ["a missing checkpoint state", { ...ok, checkpoints: [] }],
  ["an unknown checkpoint", { ...ok, checkpoints: [{ id: "x", state }] }],
  ["widths requested but absent", ok, { ...input, widths: true }],
  ["widths that were not requested", { ...ok, widths: [] }],
];
for (const [name, bad, replaced] of refused) {
  test(`refuses ${name}`, () => { expect(() => parseDriverOutput(bad, replaced ?? input)).toThrow(); });
}

test("requires a continuation state when the stream has a continuation", () => {
  const withContinuation: DriverInput = { ...input, streams: [{ ...input.streams[0]!, continuationBase64: "YQ==" }] };
  expect(() => parseDriverOutput(ok, withContinuation)).toThrow();
  expect(parseDriverOutput({ ...ok, entries: [{ ...entry, continuationState: state }] }, withContinuation).entries).toHaveLength(1);
});
