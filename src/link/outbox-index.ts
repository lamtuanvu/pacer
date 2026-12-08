import { closeSync, fstatSync, openSync, readSync, type Stats } from "node:fs";
import type { Ctx } from "../types";
import { parseOutboxEvent } from "./envelope";
import { outboxPath } from "./paths";
import type { OutboxEntry } from "./store";

export const isDiscoveryItemId = (id: unknown) => typeof id === "string" && (id.startsWith("discovery:") || id.startsWith("discovery-network:"));

/** Workflow and canvas attention ids and the orchestrator_failed kind are v3-only (run.* and canvas.* ops). */
const WORKFLOW_ATTENTION_PREFIXES = [
  "budget_warn:", "budget_spent:", "budget_msg_warn:", "budget_msg_spent:",
  "orchestrator_failed:", "step_failed:", "unresolved_wake:", "prompt_wait:", "run_review:",
  "publish_hold:", "missing_tool:", "canvas_delivery:",
] as const;

export function isWorkflowAttentionId(id: unknown): boolean {
  if (typeof id !== "string") return false;
  // Run structured questions use question:q_<id>; ordinary task asks use question:<taskId>.
  if (id.startsWith("question:q_")) return true;
  return WORKFLOW_ATTENTION_PREFIXES.some(prefix => id.startsWith(prefix));
}

export function isWorkflowAttentionItem(item: { id?: unknown; kind?: unknown; run?: unknown; unblocks?: unknown }): boolean {
  return isWorkflowAttentionId(item.id)
    || item.kind === "orchestrator_failed"
    || item.run != null
    || item.unblocks != null;
}

export interface OutboxReplay {
  /** Entries with a seq above the requested one, in file order. */
  entries: OutboxEntry[];
  /** The first retained seq above 0. */
  oldest: number | undefined;
  /**
   * For each counts entity with a seq above 0, how many discovery attention items were open then; v2 counts leave them out.
   * The open set is rebuilt from the retained outbox only, so once the item's raise is trimmed away the v2 counts over-report
   * by that item until the client fetches the next snapshot (N10). That is acceptable for a legacy client.
   */
  discoveryOpen: ReadonlyMap<number, number>;
  /** Open workflow-attention items at each counts seq; v2 counts leave them out like discovery. */
  workflowOpen: ReadonlyMap<number, number>;
  /**
   * Of those open workflow items, how many have severity other than "decide" (the snapshot
   * `problems` rule). Discovery items are not tracked here — they never adjust v2 problems.
   */
  workflowProblemsOpen: ReadonlyMap<number, number>;
}

/**
 * Where each complete line of one outbox file starts, so a replay reads only the lines after the
 * client's cursor. `end` always follows a newline; a line still being written stays unindexed.
 */
interface OutboxIndex {
  dev: number;
  ino: number;
  mtimeMs: number;
  end: number;
  head: Buffer;
  last: Buffer;
  offsets: number[];
  /** Running maximum of seq, so the search is correct even if a writer appended out of order. */
  maxSeq: number[];
  oldest: number | undefined;
  open: Set<string>;
  openAt: Map<number, number>;
  /** Open workflow attention id → severity (snapshot problems: severity !== "decide"). */
  workflowOpen: Map<string, string>;
  workflowOpenAt: Map<number, number>;
  workflowProblemsAt: Map<number, number>;
}

const MAX_INDEXED_FILES = 16;
const indexes = new Map<string, OutboxIndex>();
/** Counts index builds from offset 0, for tests. */
export const outboxIndexStats = { rebuilds: 0 };

export function replayOutbox(ctx: Ctx, since: number): OutboxReplay {
  const path = outboxPath(ctx);
  let fd: number;
  try { fd = openSync(path, "r"); } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error;
    indexes.delete(path);
    return { entries: [], oldest: undefined, discoveryOpen: new Map(), workflowOpen: new Map(), workflowProblemsOpen: new Map() };
  }
  try {
    const stat = fstatSync(fd);
    let index = indexes.get(path);
    if (!index || !unchangedBefore(fd, stat, index)) { index = emptyIndex(stat); outboxIndexStats.rebuilds++; }
    indexes.delete(path);
    indexes.set(path, index);
    if (indexes.size > MAX_INDEXED_FILES) indexes.delete(indexes.keys().next().value!);
    index.mtimeMs = stat.mtimeMs;

    const from = firstOffsetAfter(index, since);
    const bytes = readRange(fd, from, stat.size);
    const entries: OutboxEntry[] = [];
    let oldest = index.oldest, unterminatedCounts: [number, number, number, number] | undefined;
    // Decoding once is faster than per line. A newline byte never sits inside a UTF-8 sequence, so lines pair with
    // offsets; when every byte decoded to one character, string positions are byte offsets.
    const text = bytes.toString("utf8"), ascii = text.length === bytes.length;
    let start = 0;
    for (const line of text.split("\n")) {
      if (start >= bytes.length) break;
      const newline = ascii ? (start + line.length < bytes.length ? start + line.length : -1) : bytes.indexOf(10, start);
      const stop = newline < 0 ? bytes.length : newline + 1;
      const entry = parseLine(line);
      if (newline >= 0 && from + start >= index.end) addLine(index, entry, from + start, bytes.subarray(start, stop));
      else if (newline < 0 && entry && entry.seq > 0) {
        // A complete record without its newline counts now but is indexed only once it ends.
        oldest ??= entry.seq;
        const env = entry.envelope;
        if (env.type === "entity" && env.data.kind === "counts") {
          unterminatedCounts = [
            entry.seq,
            index.open.size,
            index.workflowOpen.size,
            workflowProblemCount(index.workflowOpen),
          ];
        }
      }
      if (entry && entry.seq > since) entries.push(entry);
      start = stop;
    }
    // Match Rust: only aggregates for counts seqs still in the replay window.
    const filterAt = <T>(map: Map<number, T>) => {
      const out = new Map<number, T>();
      for (const [seq, value] of map) if (seq > since) out.set(seq, value);
      return out;
    };
    const discoveryOpen = filterAt(index.openAt);
    const workflowOpen = filterAt(index.workflowOpenAt);
    const workflowProblemsOpen = filterAt(index.workflowProblemsAt);
    if (unterminatedCounts && unterminatedCounts[0] > since) {
      discoveryOpen.set(unterminatedCounts[0], unterminatedCounts[1]);
      workflowOpen.set(unterminatedCounts[0], unterminatedCounts[2]);
      workflowProblemsOpen.set(unterminatedCounts[0], unterminatedCounts[3]);
    }
    return { entries, oldest: index.oldest ?? oldest, discoveryOpen, workflowOpen, workflowProblemsOpen };
  } finally { closeSync(fd); }
}

function workflowProblemCount(open: Map<string, string>): number {
  let n = 0;
  for (const severity of open.values()) if (severity !== "decide") n++;
  return n;
}

function emptyIndex(stat: Stats): OutboxIndex {
  return {
    dev: stat.dev, ino: stat.ino, mtimeMs: stat.mtimeMs, end: 0, head: Buffer.alloc(0), last: Buffer.alloc(0),
    offsets: [], maxSeq: [], oldest: undefined, open: new Set(), openAt: new Map(),
    workflowOpen: new Map(), workflowOpenAt: new Map(), workflowProblemsAt: new Map(),
  };
}

/** Rotation replaces the file and rewrites change its first or last indexed line; either rebuilds the index. */
function unchangedBefore(fd: number, stat: Stats, index: OutboxIndex): boolean {
  if (stat.dev !== index.dev || stat.ino !== index.ino || stat.size < index.end) return false;
  if (stat.size === index.end && stat.mtimeMs !== index.mtimeMs) return false;
  return readRange(fd, 0, index.head.length).equals(index.head) &&
    readRange(fd, index.end - index.last.length, index.end).equals(index.last);
}

function firstOffsetAfter(index: OutboxIndex, since: number): number {
  let low = 0, high = index.maxSeq.length;
  while (low < high) {
    const mid = (low + high) >>> 1;
    if (index.maxSeq[mid]! > since) high = mid; else low = mid + 1;
  }
  return low < index.offsets.length ? index.offsets[low]! : index.end;
}

function addLine(index: OutboxIndex, entry: OutboxEntry | null, offset: number, line: Buffer): void {
  if (index.end === 0) index.head = Buffer.from(line);
  index.last = Buffer.from(line);
  index.end = offset + line.length;
  if (!entry) return;
  index.offsets.push(offset);
  index.maxSeq.push(Math.max(entry.seq, index.maxSeq.at(-1) ?? -Infinity));
  if (entry.seq <= 0) return;
  index.oldest ??= entry.seq;
  const env = entry.envelope;
  if (env.type !== "entity") return;
  if (env.data.kind === "attention") {
    if (isDiscoveryItemId(env.data.id)) {
      if (env.data.removed) index.open.delete(env.data.id); else index.open.add(env.data.id);
    }
    const value = !env.data.removed && env.data.value && typeof env.data.value === "object"
      ? env.data.value as { kind?: unknown; severity?: unknown }
      : null;
    if (isWorkflowAttentionItem({ id: env.data.id, kind: value?.kind })
      || (env.data.removed && index.workflowOpen.has(env.data.id))) {
      if (env.data.removed) index.workflowOpen.delete(env.data.id);
      else {
        index.workflowOpen.set(
          env.data.id,
          typeof value?.severity === "string" ? value.severity : "",
        );
      }
    }
  }
  if (env.data.kind === "counts") {
    index.openAt.set(entry.seq, index.open.size);
    index.workflowOpenAt.set(entry.seq, index.workflowOpen.size);
    index.workflowProblemsAt.set(entry.seq, workflowProblemCount(index.workflowOpen));
  }
}

function parseLine(line: string): OutboxEntry | null {
  if (!line) return null;
  try {
    const raw = JSON.parse(line) as { seq?: unknown; at?: unknown; envelope?: unknown };
    const envelope = parseOutboxEvent(raw.envelope);
    if (typeof raw.seq === "number" && envelope) return { seq: raw.seq, ...(typeof raw.at === "number" ? { at: raw.at } : {}), envelope };
  } catch { /* skip torn line */ }
  return null;
}

function readRange(fd: number, from: number, to: number): Buffer {
  const buffer = Buffer.allocUnsafe(Math.max(0, to - from));
  let filled = 0;
  while (filled < buffer.length) {
    const read = readSync(fd, buffer, filled, buffer.length - filled, from + filled);
    if (read === 0) break;
    filled += read;
  }
  return buffer.subarray(0, filled);
}
