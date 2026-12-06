import { createHash } from "node:crypto";

export interface ExtendedStream {
  id: string; tags: string[]; data: string; chunkSizes: number[];
  /** Written after the checkpoint is restored. */
  continuation?: string;
  /** Applied after `at` bytes of `data`. */
  resizes?: { at: number; cols: number; rows: number }[];
  /** The stream contains terminal queries whose replies are compared. */
  queries?: boolean;
}
export interface ExtendedCorpus { schema: 1; cols: 120; rows: 40; streams: ExtendedStream[]; sha256: string }
export const extendedPath = new URL("../../test/fixtures/sessions/replay-extended.json", import.meta.url);

const chunkSizes = [1, 2, 3, 5, 8, 13];
const bytes = (text: string) => Buffer.byteLength(text);
function redraw(rows: number, width: number) {
  let out = "";
  for (let row = 1; row <= rows; row++) out += `\x1b[${row};1H\x1b[4${row % 8}mrow ${row} ${"#".repeat(width)}\x1b[0m`;
  return out;
}
const resizeShrink = ("w".repeat(60) + "\r\n").repeat(50);
const growAlt = "\x1b[?1049h" + redraw(40, 100);

export function extendedStreams(): ExtendedStream[] {
  const make = (id: string, tags: string[], data: string, extra: Partial<ExtendedStream> = {}): ExtendedStream => ({ id, tags, data, chunkSizes, ...extra });
  return [
    make("continue-insert", ["continuation", "insert-mode"], "abcdef\r\x1b[2C\x1b[4h", { continuation: "XY\x1b[4l!" }),
    make("continue-wrap-off", ["continuation", "autowrap"], "\x1b[?7l" + "a".repeat(118), { continuation: "bcdef" }),
    make("continue-origin", ["continuation", "origin-mode"], "\x1b[5;20r\x1b[?6h\x1b[3;1Hin", { continuation: "\x1b[Hhome" }),
    make("continue-attrs", ["continuation", "attributes"], "\x1b[1;3;4;9;38;5;196mstyled", { continuation: "more\x1b[0m" }),
    make("continue-alt", ["continuation", "alternate"], "main\x1b[?1049halt\x1b[?25l", { continuation: "\x1b[?1049lback" }),
    make("continue-charset", ["continuation", "charset"], "\x1b(0lqqk\x1b(B", { continuation: "\x1b(0x\x1b(B" }),
    make("resize-shrink", ["resize", "reflow"], resizeShrink, { resizes: [{ at: bytes(resizeShrink), cols: 80, rows: 24 }] }),
    make("resize-grow-alt", ["resize", "alternate"], growAlt, { resizes: [{ at: Math.floor(bytes(growAlt) / 2), cols: 160, rows: 50 }] }),
    make("queries", ["queries"], "\x1b[c\x1b[>c\x1b[5n\x1b[6n\x1b]10;?\x1b\\\x1b]11;?\x1b\\", { queries: true }),
    make("tabs", ["tabs"], "a\tb\x1bH\r\x1b[3g\tc\x1b[0g"),
    make("reverse-index-region", ["region"], "\x1b[2;5r\x1b[2H\x1bM\x1bMtext"),
    make("bce-erase", ["erase", "color"], "\x1b[44m\x1b[2J\x1b[5;5H\x1b[K"),
    make("decsc-pen", ["save-restore", "attributes"], "\x1b[31m\x1b7\x1b[0mplain\x1b8red"),
    make("combining-edge", ["unicode", "wrap"], "x".repeat(119) + "e\u0301z"),
    make("wide-edge-continue", ["unicode", "wrap", "continuation"], "x".repeat(119) + "中", { continuation: "y" }),
  ];
}

export function buildExtended(): { text: string; corpus: ExtendedCorpus } {
  const body = { schema: 1 as const, cols: 120 as const, rows: 40 as const, streams: extendedStreams() };
  const text = JSON.stringify(body, null, 2) + "\n";
  return { text, corpus: { ...body, sha256: createHash("sha256").update(text).digest("hex") } };
}

export async function loadExtended(): Promise<ExtendedCorpus> {
  const bytes = await Bun.file(extendedPath).bytes();
  const corpus = JSON.parse(Buffer.from(bytes).toString());
  if (corpus.schema !== 1 || corpus.cols !== 120 || corpus.rows !== 40 || !Array.isArray(corpus.streams) || corpus.streams.length < 15
    || new Set(corpus.streams.map((s: ExtendedStream) => s.id)).size !== corpus.streams.length
    || corpus.streams.some((s: ExtendedStream) => !/^[a-z0-9-]+$/.test(s.id) || typeof s.data !== "string" || !Array.isArray(s.chunkSizes)
      || s.chunkSizes.some(n => !Number.isSafeInteger(n) || n < 1) || (s.resizes ?? []).some(r => !Number.isSafeInteger(r.at) || r.at < 0 || r.cols < 2 || r.rows < 1))) {
    throw new Error("Invalid extended corpus");
  }
  return { ...corpus, sha256: createHash("sha256").update(bytes).digest("hex") };
}

if (import.meta.main) {
  const { text } = buildExtended();
  if (process.argv.includes("--write")) { await Bun.write(extendedPath, text); console.log(`wrote ${extendedPath.pathname}`); }
  else if (process.argv.includes("--check")) {
    if (await Bun.file(extendedPath).text() !== text) { console.error("replay-extended.json is stale; run with --write"); process.exit(1); }
  } else console.log(text);
}
