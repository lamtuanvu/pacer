/**
 * The identity driver: xterm.js itself, using the production `Screen` checkpoint. It validates the gate (every
 * hard check except the recorded TS checkpoint defects must pass for it) and is the control for negative tests.
 */
import { xtermReference, xtermRestore, xtermWidths } from "../oracle";
import type { DriverInput, DriverOutput } from "../protocol";
import type { GateStream } from "../corpus";

export async function xtermDriver(input: DriverInput): Promise<DriverOutput> {
  const entries: DriverOutput["entries"] = [];
  for (const wire of input.streams) {
    const stream: GateStream = {
      id: wire.id, tags: [], cols: wire.cols, rows: wire.rows, data: Buffer.from(wire.dataBase64, "base64"), chunkSizes: wire.chunkSizes,
      continuation: wire.continuationBase64 === null ? null : Buffer.from(wire.continuationBase64, "base64"), resizes: wire.resizes, queries: wire.queries,
    };
    const reference = await xtermReference(stream, wire.chunkSizes);
    const replay = Buffer.from(reference.replayBase64, "base64");
    entries.push({
      id: wire.id, state: reference.state, replayBase64: reference.replayBase64, repliesBase64: reference.repliesBase64,
      plainCursor: reference.plainCursor, plainViewport: reference.plainViewport,
      selfRoundtripState: await xtermRestore(reference.finalCols, reference.finalRows, replay),
      continuationState: stream.continuation ? await xtermRestore(reference.finalCols, reference.finalRows, replay, stream.continuation) : null,
    });
  }
  const checkpoints: DriverOutput["checkpoints"] = [];
  for (const checkpoint of input.checkpoints) {
    checkpoints.push({ id: checkpoint.id, state: await xtermRestore(checkpoint.cols, checkpoint.rows, Buffer.from(checkpoint.ansiBase64, "base64")) });
  }
  return { schema: 2, engine: "xterm-reference", version: "6.0.0", corpusSha256: input.corpusSha256, entries, checkpoints, widths: input.widths ? xtermWidths() : null };
}

if (import.meta.main) {
  const input = JSON.parse(await Bun.stdin.text()) as DriverInput;
  process.stdout.write(JSON.stringify(await xtermDriver(input)));
}
