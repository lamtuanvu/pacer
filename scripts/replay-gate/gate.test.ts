import { expect, test } from "bun:test";
import { runGate, type Check, type Driver } from "./gate";
import { xtermDriver } from "./drivers/xterm-reference";
import type { DriverOutput } from "./protocol";

/** TS checkpoint defects recorded in test/session-replay-gate.test.ts; the identity driver inherits them in H2/H4. */
const inherited = ["bce-erase", "reverse-index-region"];
const passing: Check[] = ["H1", "H5", "H6", "H7", "H8", "H9", "H11"];

const failuresOf = (report: Awaited<ReturnType<typeof runGate>>, check: Check) => [...new Set(report.hard[check].failures.map(f => f.id.replace(/ \(.*\)$/, "")))].sort();

test("the xterm identity driver passes every check except the inherited TS checkpoint defects", async () => {
  const report = await runGate({ driver: xtermDriver, browserDir: null });
  for (const check of passing) expect(report.hard[check]).toEqual({ pass: true, failures: [] });
  expect(failuresOf(report, "H2")).toEqual(inherited);
  expect(failuresOf(report, "H4")).toEqual(inherited);
  expect(report.hard.H3.pass).toBeNull();
  expect(report.verdict).toBe("FAIL");
}, 120_000);

// Negative controls: each corrupts exactly one thing, and exactly the matching check must notice.
const corrupt = (mutate: (output: DriverOutput, chunks: number[]) => void): Driver => async input => {
  const output = await xtermDriver(input);
  mutate(output, input.streams[0]!.chunkSizes);
  return output;
};
// Mutations that apply to every driver call also move the chunk-independence runs (H6).
const alsoMoves: Partial<Record<Check, Check[]>> = { H1: ["H6"], H9: ["H6"] };
const cases: [string, Check, Driver][] = [
  ["a wrong cursor in the source state", "H1", corrupt(output => { output.entries.find(e => e.id === "attributes")!.state.cursorX += 1; })],
  ["a wrong width", "H8", corrupt(output => { output.widths?.pop(); })],
  ["a wrong reply", "H7", corrupt(output => { output.entries.find(e => e.id === "queries")!.repliesBase64[0] = Buffer.from("x").toString("base64"); })],
  ["wrong plain text", "H11", corrupt(output => { output.entries.find(e => e.id === "attributes")!.plainCursor += "!"; })],
  ["a lost continuation", "H5", corrupt(output => { output.entries.find(e => e.id === "continue-insert")!.continuationState!.cursorX += 1; })],
  ["a state that depends on chunking", "H6", corrupt((output, chunks) => { if (chunks.length === 1 && chunks[0] === 1) output.entries.find(e => e.id === "attributes")!.state.cursorY += 1; })],
  ["a resize that is not applied", "H9", corrupt(output => { output.entries.find(e => e.id === "resize-shrink")!.state.cols = 120; })],
];
for (const [name, check, driver] of cases) {
  test(`detects ${name} as ${check}`, async () => {
    const report = await runGate({ driver, browserDir: null });
    expect(report.hard[check].pass).toBe(false);
    for (const other of passing.filter(c => c !== check && !(alsoMoves[check] ?? []).includes(c) && !(check === "H6" && c === "H1"))) expect(report.hard[other].pass).toBe(true);
  }, 120_000);
}

test("a replay with a different appearance fails H2 and H3 against Chromium", async () => {
  const browserPath = process.env.VT100_SPIKE_CHROMIUM ?? process.env.PACER_TEST_BROWSER;
  if (!browserPath) return; // pixel parity needs a browser; it is reported UNVERIFIED without one
  const driver = corrupt(output => { const entry = output.entries.find(e => e.id === "attributes")!; entry.replayBase64 = Buffer.from("different text").toString("base64"); });
  const report = await runGate({ driver, browserDir: "/tmp/replay-gate-negative" });
  expect(report.hard.H3.failures.map(f => f.id)).toContain("attributes");
  expect(report.hard.H2.failures.map(f => f.id)).toContain("attributes");
}, 300_000);
