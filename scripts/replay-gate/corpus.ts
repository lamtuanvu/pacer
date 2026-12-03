import { createHash } from "node:crypto";
import { loadCorpus } from "./replay";
import { loadExtended } from "./extended";
import { fuzzCorpus } from "./fuzz";
import type { DriverStream } from "./protocol";

export interface GateStream {
  id: string; tags: string[]; cols: number; rows: number; data: Buffer; chunkSizes: number[];
  continuation: Buffer | null; resizes: { at: number; cols: number; rows: number }[]; queries: boolean;
}
export interface GateCorpus { sha256: string; streams: GateStream[] }

/** The synthetic (24), extended (15) and `fuzz` seeded streams. The digest covers all three definitions. */
export async function loadGateCorpus(fuzz = 0): Promise<GateCorpus> {
  const synthetic = await loadCorpus(), extended = await loadExtended();
  const streams: GateStream[] = [
    ...synthetic.streams.map(s => ({ id: s.id, tags: s.tags, cols: 120, rows: 40, data: Buffer.from(s.data), chunkSizes: s.chunkSizes, continuation: null, resizes: [], queries: false })),
    ...extended.streams.map(s => ({ id: s.id, tags: s.tags, cols: 120, rows: 40, data: Buffer.from(s.data), chunkSizes: s.chunkSizes,
      continuation: s.continuation === undefined ? null : Buffer.from(s.continuation), resizes: s.resizes ?? [], queries: s.queries ?? false })),
    ...fuzzCorpus(fuzz).map(s => ({ id: s.id, tags: s.tags, cols: s.cols, rows: s.rows, data: Buffer.from(s.data), chunkSizes: s.chunkSizes, continuation: null, resizes: [], queries: false })),
  ];
  const sha256 = createHash("sha256").update(`${synthetic.sha256}\n${extended.sha256}\nfuzz=${fuzz}\n${fuzz ? createHash("sha256").update(JSON.stringify(streams.slice(-fuzz).map(s => [s.id, s.data.toString("base64")]))).digest("hex") : ""}`).digest("hex");
  return { sha256, streams };
}

export const driverStream = (s: GateStream): DriverStream => ({
  id: s.id, cols: s.cols, rows: s.rows, dataBase64: s.data.toString("base64"), chunkSizes: s.chunkSizes,
  continuationBase64: s.continuation ? s.continuation.toString("base64") : null, resizes: s.resizes, queries: s.queries,
});

/** The byte segments to write, with the resize that follows each (null for the last). */
export function segments(stream: GateStream): { bytes: Uint8Array; resize: { cols: number; rows: number } | null }[] {
  const points = [...stream.resizes].sort((a, b) => a.at - b.at);
  const out: { bytes: Uint8Array; resize: { cols: number; rows: number } | null }[] = [];
  let offset = 0;
  const emit = (end: number, resize: { cols: number; rows: number } | null) => {
    let index = 0;
    while (offset < end) {
      const size = stream.chunkSizes[index++ % stream.chunkSizes.length]!;
      const next = Math.min(end, offset + size);
      out.push({ bytes: stream.data.subarray(offset, next), resize: null }); offset = next;
    }
    if (resize) out.push({ bytes: new Uint8Array(0), resize });
  };
  for (const point of points) emit(Math.min(point.at, stream.data.length), { cols: point.cols, rows: point.rows });
  emit(stream.data.length, null);
  return out;
}
