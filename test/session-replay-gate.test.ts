import { expect, test } from "bun:test";
import { loadGateCorpus } from "../scripts/replay-gate/corpus";
import { xtermReference, xtermRestore } from "../scripts/replay-gate/oracle";
import { compareReplay, loadCorpus, reference } from "../scripts/replay-gate/replay";
import { diffStates } from "../scripts/replay-gate/state";

/**
 * Production replay stays on TypeScript `Screen` until the vt100 native gate passes.
 * Session WebSocket routes must remain forwarded while native replay is NO-GO.
 */
test("TS checkpoint replay passes the synthetic vt100 corpus", async () => {
  const corpus = await loadCorpus();
  expect(corpus.streams.length).toBeGreaterThanOrEqual(20);
  const failures: { id: string; differences: string[] }[] = [];
  for (const stream of corpus.streams) {
    const baseline = await reference(stream);
    const selfCheck = await compareReplay(baseline, baseline.replay);
    if (selfCheck.differences.length) {
      failures.push({ id: stream.id, differences: selfCheck.differences });
    }
  }
  expect(failures).toEqual([]);
});

/**
 * Known defects of the TypeScript checkpoint (SerializeAddon plus `Screen.snapshot`) found by the extended
 * corpus. The native engine must not inherit them; the oracle's `restoredState` records what xterm makes of the
 * TS checkpoint so an old recording is restored the same way. When the TS defect is fixed, delete its entry here.
 */
const tsCheckpointDefects: Record<string, string[]> = {
  "reverse-index-region": ["scrollTop", "scrollBottom"], // DECSTBM is serialized only under DECOM
  "bce-erase": ["buffer[1]", "buffer[2]", "buffer[3]"], // background-erased rows lose their background
};

test("TS checkpoint passes the extended corpus except for the recorded defects", async () => {
  const corpus = await loadGateCorpus(0);
  const found: Record<string, string[]> = {};
  for (const stream of corpus.streams) {
    const source = await xtermReference(stream);
    const replay = Buffer.from(source.replayBase64, "base64");
    const restored = await xtermRestore(source.finalCols, source.finalRows, replay);
    const differences = diffStates(source.state, restored, 3).map(d => d.field);
    if (differences.length) found[stream.id] = differences;
    if (stream.continuation && source.continuationState) {
      const continued = await xtermRestore(source.finalCols, source.finalRows, replay, stream.continuation);
      expect(diffStates(source.continuationState, continued, 3).map(d => d.field)).toEqual(tsCheckpointDefects[stream.id] ?? []);
    }
  }
  expect(found).toEqual(tsCheckpointDefects);
});
