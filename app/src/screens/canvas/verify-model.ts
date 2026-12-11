/** What the canvas says about a build, in words: the handoff, the latest comparison and each difference. Pure, so a test can read it. */
import type { BoardState } from "../../../../src/canvas/scan";
import type { StoredVerifyResult } from "../../../../src/canvas/verify-schema";
import { clock as sharedClock } from "../../../../src/view-model/time";
import type { Attempt } from "../../data/canvas";
import { SEVERITY_WORDS, type HeaderCount } from "./findings-model";

/** A refusal's words as sentences: the plugin's message and hint arrive as fragments ("only … verified", "Use …; a LAN address … loaded."). */
export const sentences = (...parts: (string | undefined)[]): string =>
  parts.filter((p): p is string => !!p).flatMap(p => p.split(/;\s+/)).map(t => t.trim()).filter(Boolean)
    .map(t => (t[0]!.toUpperCase() + t.slice(1)).replace(/([^.!?])$/, "$1.")).join(" ");
/** What the Build tab says of a failed verify, from its reason code: a refusal, a timeout (naming its limit) or another failure. */
export function attemptWords(a: Attempt): { title: string; lead: string; body: string; next: string | null } {
  if (a.code === "timeout") return { title: "Verify timed out", lead: "The last attempt ran out of time. No result was recorded.",
    body: `The built screen was not loaded and measured within ${Math.round((a.limitMs ?? 30_000) / 1000)} s (the limit of ${a.limit ?? "the page report"}).`, next: "Check that the dev server answers, then run verify again." };
  if (a.code === "invalid_input" || a.code === "not_allowed") return { title: "Verify refused", lead: "The last attempt was refused. Nothing was loaded.", body: sentences(a.message, a.hint), next: null };
  return { title: "Verify failed", lead: "The last attempt failed. No result was recorded.", body: [a.message, a.hint].filter(Boolean).join(" "), next: "Run verify again once the cause is fixed." };
}

/** The view a result or handoff came from, in words: "task:t_x" reads "Task t_x". */
export const fromWords = (from: string): string => {
  const [kind, id] = [from.slice(0, from.indexOf(":")), from.slice(from.indexOf(":") + 1)];
  return `${kind === "task" ? "Task" : "Checkout"} ${id}`;
};
/** Who made a check kept on the base board for a task (P3-R39): always the task's agent, never the person. */
export const byWords = (from: string): string => from.startsWith("task:") ? `The agent of task ${from.slice(5)}, not you` : `${fromWords(from)}, not you`;
/** How many differences a result found: the listed ones and the ones a cut list left out. */
export const foundCount = (result: Pick<StoredVerifyResult, "mismatches" | "omitted">): number => result.mismatches.length + (result.omitted ?? 0);

/** A time as every surface reads it (UI-17): "10:41" today, "Yesterday 10:41", the weekday within a week, else the date. `ms` is a Unix time in milliseconds. */
export const clock = (ms: number, now: number = Date.now()): string => sharedClock(ms / 1000, now / 1000);
export const differences = (n: number): string => `${n} ${n === 1 ? "difference" : "differences"}`;
export const size = (v: { w: number; h: number }): string => `${v.w} × ${v.h}`;

const CHECK = "M5 12l4.5 4.5L19 7";
const SEND = "M5 12h14M13 6l6 6-6 6";
/** The build state a board's header carries, as text; null when the board has no handoff to speak of. */
export function buildHeader(b: Pick<BoardState, "handoff" | "verify">): HeaderCount | null {
  if (!b.handoff) return null;
  if (b.handoff.stale) return { text: "Handoff out of date", short: "!", tone: "warn", glyph: SEVERITY_WORDS.warn.glyph };
  if (b.verify && !b.verify.stale) {
    return b.verify.mismatches
      ? { text: differences(b.verify.mismatches), short: String(b.verify.mismatches), tone: "warn", glyph: SEVERITY_WORDS.warn.glyph }
      : { text: "Matches the board", short: "", tone: "good", glyph: CHECK };
  }
  return { text: "Handed off", short: "", tone: "info", glyph: SEND };
}

/** One row of the difference list: the property, what the board expects and what was built. */
export type Rect = { x: number; y: number; w: number; h: number };
/** `name` is what a person calls the element (`button "Sign up"`), from the handoff; the selector when the handoff has no label for it. */
export interface Diff { key: string; selector: string; name: string; kind: "style" | "text" | "missing"; property: string; expected: string; actual: string; rects?: { board?: Rect; built?: Rect } }
export function diffRows(result: StoredVerifyResult): Diff[] {
  return result.mismatches.map((m): Diff => {
    const at = m.rects ? { rects: m.rects } : {}, name = result.labels?.[m.key] ?? m.selector;
    return m.kind === "style" ? { key: m.key, selector: m.selector, name, kind: m.kind, property: m.property, expected: m.expected, actual: m.actual, ...at }
      : m.kind === "text" ? { key: m.key, selector: m.selector, name, kind: m.kind, property: "text", expected: m.expected, actual: m.actual, ...at }
        : { key: m.key, selector: m.selector, name, kind: m.kind, property: "element", expected: "present", actual: "not found on the built screen", ...at };
  });
}
/** The row's word, so a state is never a colour alone. */
export const diffWord = (d: Diff): string => d.kind === "missing" ? "Missing" : "Differs";
export const diffLabel = (d: Diff, picked: boolean): string =>
  `${diffWord(d)}: ${d.property} of ${d.name}. Expected ${d.expected}. Actual ${d.actual}.${picked ? " Highlighted on the board." : ""}`;

/** What the build tab shows for a board. */
export type BuildView =
  | { kind: "none"; why: "draft" | "ready" | "incoming" | "problem" | "approved" }
  | { kind: "handed" }
  | { kind: "stale" }
  | { kind: "compared"; stale: false };
/** A design run's own copy (`checkout:run-<run id>`): the boards the person approved at its review, built from there. */
export const fromDesignRun = (view: string): boolean => /^checkout:run-run_[a-z2-7]{10}$/.test(view);
export function buildView(b: Pick<BoardState, "status" | "incoming" | "problem" | "handoff" | "verify"> & { view?: string }): BuildView {
  if (b.handoff?.stale) return { kind: "stale" };
  if (b.handoff && b.verify && !b.verify.stale) return { kind: "compared", stale: false };
  if (b.handoff) return { kind: "handed" };
  if (b.incoming && !(b.view !== undefined && fromDesignRun(b.view))) return { kind: "none", why: "incoming" };
  if (b.problem) return { kind: "none", why: "problem" };
  return { kind: "none", why: b.status };
}
