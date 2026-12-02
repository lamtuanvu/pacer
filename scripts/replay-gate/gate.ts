import { createHash } from "node:crypto";
import { mkdir, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { driverStream, loadGateCorpus, type GateStream } from "./corpus";
import { OracleCrash, oraclePath, widthsPath, xtermReference, xtermRestore, type OracleEntry } from "./oracle";
import { parseDriverOutput, type DriverInput, type DriverOutput } from "./protocol";
import { diffStates, type GateState } from "./state";

/**
 * The B5-1 replay gate (schema 2). `run.ts` keeps the schema 1 vt100 harness for the recorded spike evidence.
 *
 *   bun scripts/replay-gate/gate.ts --driver '["bun","scripts/replay-gate/drivers/xterm-reference.ts"]' --out DIR [--fuzz-count 2000] [--no-browser]
 *
 * Exit 0 PASS, 1 FAIL, 2 UNVERIFIED (the browser was unavailable and nothing else failed).
 */
export type Driver = (input: DriverInput) => Promise<DriverOutput>;
export type Check = "H1" | "H2" | "H3" | "H4" | "H5" | "H6" | "H7" | "H8" | "H9" | "H10" | "H11";
export interface Failure { id: string; detail?: unknown }
export interface Report {
  schema: 2; verdict: "PASS" | "FAIL" | "UNVERIFIED"; engine: { name: string; version: string };
  corpusSha256: string; streams: number; fuzz: number; browser: { version: string } | null; browserError: string | null;
  hard: Record<Check, { pass: boolean | null; failures: Failure[] }>; manual: string[];
  /** Fuzz streams on which xterm.js itself throws; they are excluded from every check. */
  oracleCrashes: Failure[];
}

export function spawnDriver(argv: string[]): Driver {
  return async input => {
    const child = Bun.spawn(argv, { stdin: "pipe", stdout: "pipe", stderr: "pipe", timeout: 15 * 60_000, maxBuffer: 1 << 30 });
    child.stdin.write(JSON.stringify(input)); await child.stdin.end();
    const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
    if (code !== 0) throw new Error(`Driver exited ${code}: ${stderr.slice(-2000)}`);
    return JSON.parse(stdout) as DriverOutput;
  };
}

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
const stateFailure = (id: string, expected: GateState, actual: GateState): Failure => ({ id, detail: diffStates(expected, actual, 3) });

export interface GateOptions { driver: Driver; fuzz?: number; browserDir?: string | null }

export async function runGate(options: GateOptions): Promise<Report> {
  const fuzz = options.fuzz ?? 0;
  const full = await loadGateCorpus(fuzz);
  const committed = await Bun.file(oraclePath).json() as { entries: OracleEntry[] };
  const committedById = new Map(committed.entries.map(entry => [entry.id, entry]));
  const oracle = new Map<string, OracleEntry>();
  const oracleCrashes: Failure[] = [];
  for (const stream of full.streams) {
    const known = committedById.get(stream.id);
    if (known) { oracle.set(stream.id, known); continue; }
    try { oracle.set(stream.id, await xtermReference(stream)); }
    catch (error) { if (!(error instanceof OracleCrash)) throw error; oracleCrashes.push({ id: stream.id, detail: error.message }); }
  }
  const corpus = { sha256: createHash("sha256").update(`${full.sha256}\n${oracleCrashes.map(c => c.id).join(",")}`).digest("hex"), streams: full.streams.filter(stream => oracle.has(stream.id)) };
  const widths = (await Bun.file(widthsPath).json() as { ranges: [number, number, number][] }).ranges;
  const input = (chunks?: number[], withWidths = false): DriverInput => ({
    schema: 2, corpusSha256: corpus.sha256, scrollback: 5000, widths: withWidths,
    streams: corpus.streams.map(stream => ({ ...driverStream(stream), chunkSizes: chunks ?? stream.chunkSizes })),
    checkpoints: corpus.streams.map(stream => ({ id: stream.id, cols: oracle.get(stream.id)!.state.cols, rows: oracle.get(stream.id)!.state.rows, ansiBase64: oracle.get(stream.id)!.replayBase64 })),
  });
  const main = input(undefined, true);
  const output = parseDriverOutput(await options.driver(main), main);
  const hard: Report["hard"] = Object.fromEntries((["H1", "H2", "H3", "H4", "H5", "H6", "H7", "H8", "H9", "H10", "H11"] as Check[]).map(check => [check, { pass: true as boolean | null, failures: [] as Failure[] }])) as Report["hard"];
  const fail = (check: Check, failure: Failure) => { hard[check].pass = false; hard[check].failures.push(failure); };
  const byId = new Map(output.entries.map(entry => [entry.id, entry]));
  const checkpointById = new Map(output.checkpoints.map(entry => [entry.id, entry.state]));
  const isFuzz = (stream: GateStream) => stream.tags.includes("fuzz");

  for (const stream of corpus.streams) {
    const expected = oracle.get(stream.id)!, entry = byId.get(stream.id)!;
    const replay = Buffer.from(entry.replayBase64, "base64");
    const category: Check = isFuzz(stream) ? "H10" : stream.resizes.length ? "H9" : "H1";
    if (!same(entry.state, expected.state)) fail(category, stateFailure(stream.id, expected.state, entry.state));
    // H2: the native replay, written into a fresh xterm, reproduces the source state.
    const restored = await xtermRestore(expected.state.cols, expected.state.rows, replay);
    if (!same(restored, expected.state)) fail("H2", stateFailure(stream.id, expected.state, restored));
    // H4: native restore of its own replay, and of the TS-written checkpoint.
    if (!same(entry.selfRoundtripState, expected.state)) fail("H4", { id: `${stream.id} (own replay)`, detail: diffStates(expected.state, entry.selfRoundtripState, 3) });
    const checkpoint = checkpointById.get(stream.id)!;
    if (!same(checkpoint, expected.restoredState)) fail("H4", { id: `${stream.id} (TS checkpoint)`, detail: diffStates(expected.restoredState, checkpoint, 3) });
    // H5: continuation after restore.
    if (stream.continuation) {
      if (!same(entry.continuationState, expected.continuationState)) fail("H5", { id: `${stream.id} (native)`, detail: entry.continuationState && expected.continuationState ? diffStates(expected.continuationState, entry.continuationState, 3) : "missing" });
      const viaXterm = await xtermRestore(expected.state.cols, expected.state.rows, replay, stream.continuation);
      if (!same(viaXterm, expected.continuationState)) fail("H5", { id: `${stream.id} (xterm restoring the native replay)`, detail: diffStates(expected.continuationState!, viaXterm, 3) });
    }
    // H7: replies, byte for byte.
    if (!same(entry.repliesBase64, expected.repliesBase64)) fail("H7", { id: stream.id, detail: { expected: expected.repliesBase64, actual: entry.repliesBase64 } });
    // H11: plain text.
    if (entry.plainCursor !== expected.plainCursor || entry.plainViewport !== expected.plainViewport) fail("H11", { id: stream.id });
  }

  // H6: chunk independence. xterm.js is itself chunk dependent on some streams (ZWJ sequences), so the native state at
  // each chunking is compared with xterm's at the same chunking.
  for (const [label, chunks] of [["chunk size 1", [1]], ["one chunk", [1 << 30]]] as const) {
    const run = input(chunks);
    const other = parseDriverOutput(await options.driver(run), run);
    for (const entry of other.entries) {
      let expected: GateState;
      try { expected = (await xtermReference(corpus.streams.find(stream => stream.id === entry.id)!, chunks)).state; }
      catch (error) { if (error instanceof OracleCrash) continue; throw error; }
      if (!same(entry.state, expected)) fail("H6", { id: `${entry.id} (${label})`, detail: diffStates(expected, entry.state, 3) });
    }
  }

  // H8: widths.
  if (!same(output.widths, widths)) {
    const flat = new Map<number, number>(), actual = new Map<number, number>();
    for (const [a, b, w] of widths) for (let cp = a; cp <= b; cp++) flat.set(cp, w);
    for (const [a, b, w] of output.widths ?? []) for (let cp = a; cp <= b; cp++) actual.set(cp, w);
    const wrong: number[] = [];
    for (const cp of new Set([...flat.keys(), ...actual.keys()])) if ((flat.get(cp) ?? 1) !== (actual.get(cp) ?? 1)) wrong.push(cp);
    fail("H8", { id: "widths", detail: { count: wrong.length, first: wrong.sort((a, b) => a - b).slice(0, 20).map(cp => `U+${cp.toString(16).toUpperCase()}`) } });
  }

  // H3: pixels, Chromium xterm.js 6, default renderer, 120x40 streams without resizes.
  let browserVersion: string | null = null, browserError: string | null = null;
  if (options.browserDir !== null) {
    const { browserComparator } = await import("./browser");
    try {
      const browser = await browserComparator(options.browserDir ?? ".work/fixtures/replay-gate/screenshots");
      browserVersion = browser.version;
      try {
        for (const stream of corpus.streams) {
          if (isFuzz(stream) || stream.resizes.length || stream.continuation) continue;
          const pixels = await browser.compare(stream.id, stream.data.toString("utf8"), Buffer.from(byId.get(stream.id)!.replayBase64, "base64").toString("utf8"));
          if (!pixels.equal) fail("H3", { id: stream.id, detail: { source: pixels.referencePixels.sha256, native: pixels.candidatePixels.sha256 } });
        }
      } finally { await browser.close(); }
    } catch (error) { browserError = error instanceof Error ? error.message.split("\n")[0]! : String(error); }
  }
  if (options.browserDir === null || browserError) hard.H3.pass = null;
  if (fuzz === 0) hard.H10.pass = null;

  const failed = Object.values(hard).some(check => check.pass === false);
  const unverified = Object.values(hard).some(check => check.pass === null);
  return {
    schema: 2, verdict: failed ? "FAIL" : unverified ? "UNVERIFIED" : "PASS",
    engine: { name: output.engine, version: output.version }, corpusSha256: corpus.sha256, streams: corpus.streams.filter(stream => !isFuzz(stream)).length, fuzz: corpus.streams.filter(isFuzz).length,
    browser: browserVersion ? { version: browserVersion } : null, browserError, hard, oracleCrashes,
    manual: ["H12 governance (license, crates.io pin, RUST-1, CRATE-5/9) and soft scores S1-S6 are recorded by hand in the decision report"],
  };
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  const option = (name: string) => { const at = args.indexOf(name); return at < 0 ? undefined : args[at + 1]; };
  const driverArgv = JSON.parse(option("--driver") ?? "null") as string[] | null;
  if (!Array.isArray(driverArgv) || !driverArgv.every(part => typeof part === "string")) throw new Error("--driver takes a JSON argv array");
  const out = resolve(option("--out") ?? ".work/fixtures/replay-gate/results");
  await mkdir(out, { recursive: true });
  const report = await runGate({ driver: spawnDriver(driverArgv), fuzz: Number(option("--fuzz-count") ?? 0), browserDir: args.includes("--no-browser") ? null : join(out, "screenshots") });
  const text = JSON.stringify(report, null, 2) + "\n";
  await writeFile(join(out, "report.json"), text);
  const digest = createHash("sha256").update(text).digest("hex").slice(0, 12);
  console.log(JSON.stringify({ verdict: report.verdict, engine: report.engine, digest, hard: Object.fromEntries(Object.entries(report.hard).map(([k, v]) => [k, v.pass === null ? "UNVERIFIED" : v.pass ? "pass" : `FAIL ${v.failures.map(f => f.id).slice(0, 8).join(", ")}${v.failures.length > 8 ? ` (+${v.failures.length - 8})` : ""}`])) }, null, 2));
  process.exitCode = report.verdict === "PASS" ? 0 : report.verdict === "FAIL" ? 1 : 2;
}
