import type { ExtendedStream } from "./extended";

/** xorshift32, so a seed names one stream on every machine. */
export function prng(seed: number) {
  let state = (seed * 2654435761) >>> 0 || 1;
  const next = () => { state ^= state << 13; state >>>= 0; state ^= state >>> 17; state ^= state << 5; state >>>= 0; return state; };
  return { next, below: (n: number) => next() % n, pick: <T>(items: readonly T[]) => items[next() % items.length]! };
}

const sgr = [0, 1, 2, 3, 4, 5, 7, 8, 9, 22, 23, 24, 27, 29, 39, 49, 53, 55, ...Array.from({ length: 8 }, (_, i) => 30 + i),
  ...Array.from({ length: 8 }, (_, i) => 40 + i), ...Array.from({ length: 8 }, (_, i) => 90 + i)];
const text = ["a", "b", "hello", "0123456789", "中文", "😀", "👩‍💻", "e\u0301", "~", "x"];

export interface FuzzStream extends ExtendedStream { cols: number; rows: number }

/** 200-2,000 tokens from the B5-1 fuzz grammar; every chunk size is in 1..13. */
export function fuzzStream(seed: number, cols: number, rows: number): FuzzStream {
  const random = prng(seed);
  const count = 200 + random.below(1801);
  let data = "";
  for (let n = 0; n < count; n++) {
    const arg = (limit: number) => 1 + random.below(limit);
    switch (random.below(24)) {
      case 0: case 1: case 2: case 3: data += random.pick(text); break;
      case 4: data += random.pick(["\r", "\n", "\r\n", "\b", "\t"]); break;
      case 5: data += `\x1b[${arg(rows)};${arg(cols)}H`; break;
      case 6: data += `\x1b[${arg(5)}${random.pick(["A", "B", "C", "D"])}`; break;
      case 7: data += `\x1b[${random.below(3)}J`; break;
      case 8: data += `\x1b[${random.below(3)}K`; break;
      case 9: data += `\x1b[${arg(4)}${random.pick(["@", "P", "L", "M", "S", "T"])}`; break;
      case 10: case 11: case 12: data += `\x1b[${random.pick(sgr)}m`; break;
      case 13: data += `\x1b[38;5;${random.below(256)}m`; break;
      case 14: data += `\x1b[38;2;${random.below(256)};${random.below(256)};${random.below(256)}m`; break;
      case 15: { const top = arg(rows - 1); data += `\x1b[${top};${top + arg(rows - top)}r`; break; }
      case 16: data += `\x1b[?6${random.pick(["h", "l"])}`; break;
      case 17: data += `\x1b[?7${random.pick(["h", "l"])}`; break;
      case 18: data += `\x1b[4${random.pick(["h", "l"])}`; break;
      case 19: data += random.pick(["\x1b7", "\x1b8"]); break;
      case 20: data += `\x1b[?1049${random.pick(["h", "l"])}`; break;
      case 21: data += `\x1b[?25${random.pick(["h", "l"])}`; break;
      default: data += random.pick(text).repeat(arg(8)); break;
    }
  }
  const chunkSizes = Array.from({ length: 6 }, () => 1 + random.below(13));
  return { id: `fuzz-${seed}`, tags: ["fuzz"], data, chunkSizes, cols, rows };
}

/** Seeds 1..count: 40x12 for the first half, 120x40 for the rest. */
export function fuzzCorpus(count: number): FuzzStream[] {
  return Array.from({ length: count }, (_, i) => fuzzStream(i + 1, i < count / 2 ? 40 : 120, i < count / 2 ? 12 : 40));
}
