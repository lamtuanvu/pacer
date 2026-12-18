// Messages between the canvas page and the bridge script inside a board frame (phase 2).
// The frame is untrusted: everything it sends is validated with `fromFrameSchema`, carries only
// geometry and short strings, and never counts as the person's consent. The pure helpers at the
// bottom (`buildSelector`, `parseToFrame`) are embedded into the injected script by bridge.ts via
// `Function.prototype.toString`, so each one is self-contained: no imports, no module constants,
// no helper calls; they may read the `LIMITS` object, which the script declares before them.
import { z } from "zod";
import { SELECTOR_MAX, TEXT_MAX, type ElementHit } from "../params/canvas";
import { REPORT, reportElementSchema, type ReportElement } from "./report-schema";

export const BRIDGE_VERSION = 1;
/** The first window message a document accepts; its transferred port carries all later traffic. */
export const BRIDGE_INIT_TYPE = "pacer-canvas-init";
/** Messages per second the host accepts from one frame; extras are dropped (enforced host-side). */
export const FRAME_MESSAGE_RATE = 60;
export const LOCATE_MAX = 200;
export const KEY_MAX = 128;
/** The one place the bounds live: the schema below uses them, and BRIDGE_SOURCE embeds this object
 *  as `LIMITS` for the self-contained helpers (so the two cannot drift). */
export const LIMITS = { selector: SELECTOR_MAX, text: TEXT_MAX, items: LOCATE_MAX, key: KEY_MAX } as const;

export type LocateAnchor = { key: string; selector?: string; text?: string };

/** host -> frame, over the transferred MessagePort */
export type ToFrame =
  | { t: "pick"; on: boolean }
  | { t: "locate"; id: number; anchors: LocateAnchor[] }
  | { t: "highlight"; selector: string | null }
  | { t: "scroll"; selector: string }
  /** Which element is at this point of the frame's viewport? Answered with `element`. */
  | { t: "probe"; id: number; x: number; y: number }
  /** The next (or previous) element in reading order after `from`; null starts at the first (or last). Answered with `element`. */
  | { t: "step"; id: number; from: string | null; by: 1 | -1 }
  /** The computed layout of the whole document. Answered with `report`, in chunks. */
  | { t: "report"; id: number };

export type LocatedItem = { key: string; bySelector: ElementHit | null; byText: ElementHit | null };

/** frame -> host */
export type FromFrame =
  | { t: "ready"; v: 1; size: { w: number; h: number } }
  | { t: "hit"; hit: ElementHit | null; point: { x: number; y: number } }
  | { t: "located"; id: number; items: LocatedItem[] }
  | { t: "resized"; size: { w: number; h: number } }
  /** Answers `probe` and `step`; a null hit is the board itself (or the end of its elements). */
  | { t: "element"; id: number; hit: ElementHit | null }
  | { t: "scrolled"; x: number; y: number }
  /** Part `seq` (from 0) of the answer to `report`; `truncated` and `pageBackground` hold for the whole report in the last one. */
  | { t: "report"; id: number; seq: number; last: boolean; truncated: boolean; elements: ReportElement[]; pageBackground?: string };

const num = z.number().finite();
const size = z.object({ w: num, h: num }).strict();
const hitSchema = z.object({
  selector: z.string().max(SELECTOR_MAX),
  text: z.string().max(TEXT_MAX),
  rect: z.object({ x: num, y: num, w: num, h: num }).strict(),
}).strict();

export const fromFrameSchema: z.ZodType<FromFrame> = z.discriminatedUnion("t", [
  z.object({ t: z.literal("ready"), v: z.literal(1), size }).strict(),
  z.object({ t: z.literal("hit"), hit: hitSchema.nullable(), point: z.object({ x: num, y: num }).strict() }).strict(),
  z.object({
    t: z.literal("located"),
    id: z.number().int(),
    items: z.array(z.object({ key: z.string().max(KEY_MAX), bySelector: hitSchema.nullable(), byText: hitSchema.nullable() }).strict()).max(LOCATE_MAX),
  }).strict(),
  z.object({ t: z.literal("resized"), size }).strict(),
  z.object({ t: z.literal("element"), id: z.number().int(), hit: hitSchema.nullable() }).strict(),
  z.object({ t: z.literal("scrolled"), x: num, y: num }).strict(),
  z.object({ t: z.literal("report"), id: z.number().int(), seq: z.number().int(), last: z.boolean(), truncated: z.boolean(), elements: z.array(reportElementSchema).max(REPORT.chunk), pageBackground: z.string().max(REPORT.style).optional() }).strict(),
]);

/** What the selector builder needs from an element. */
export interface ElementLike {
  tagName: string;
  id?: string;
  parentElement: ElementLike | null;
  children: ArrayLike<ElementLike>;
}

/**
 * A CSS selector that resolves back to `el`: `#id` when the id is CSS-safe and unique, otherwise
 * a `tag:nth-of-type(n)` path from the nearest unique id (or the root). `count` reports how many
 * elements a selector matches. Never longer than 512 characters: a too-long path falls back to the
 * shortest unique tail of it, else null (a truncated selector would be invalid).
 * Self-contained: embedded into the bridge script.
 */
export function buildSelector(el: ElementLike, count: (selector: string) => number): string | null {
  const segs: string[] = [];
  let cur: ElementLike | null = el;
  for (let depth = 0; cur && depth < 512; depth++) {
    const id = cur.id;
    if (typeof id === "string" && /^[A-Za-z_][A-Za-z0-9_-]*$/.test(id) && count("#" + id) === 1) {
      segs.unshift("#" + id);
      break;
    }
    const tag = String(cur.tagName).toLowerCase();
    if (!/^[a-z][a-z0-9-]*$/.test(tag)) return null;
    const parent: ElementLike | null = cur.parentElement;
    if (!parent) { segs.unshift(tag); break; }
    let n = 0;
    for (let i = 0; i < parent.children.length; i++) {
      const sibling = parent.children[i]!;
      if (String(sibling.tagName).toLowerCase() === tag) n++;
      if (sibling === cur) break;
    }
    segs.unshift(tag + ":nth-of-type(" + n + ")");
    cur = parent;
  }
  const full = segs.join(" > ");
  if (full.length <= LIMITS.selector) return full;
  for (let i = segs.length - 1; i >= 0; i--) {
    const tail = segs.slice(i).join(" > ");
    if (tail.length > LIMITS.selector) break;
    if (count(tail) === 1) return tail;
  }
  return null;
}

/**
 * Validates a host message inside the frame; returns a clean copy (unknown keys dropped, strings
 * bounded) or null. Self-contained: embedded into the bridge script.
 */
export function parseToFrame(data: unknown): ToFrame | null {
  const str = (v: unknown, max: number): v is string => typeof v === "string" && v.length <= max;
  const int = (v: unknown): v is number => Number.isInteger(v);
  if (!data || typeof data !== "object") return null;
  const d = data as Record<string, unknown>;
  if (d.t === "pick") return typeof d.on === "boolean" ? { t: "pick", on: d.on } : null;
  if (d.t === "scroll") return str(d.selector, LIMITS.selector) ? { t: "scroll", selector: d.selector } : null;
  if (d.t === "highlight") {
    if (d.selector === null) return { t: "highlight", selector: null };
    return str(d.selector, LIMITS.selector) ? { t: "highlight", selector: d.selector } : null;
  }
  if (d.t === "locate") {
    if (!int(d.id) || !Array.isArray(d.anchors) || d.anchors.length > LIMITS.items) return null;
    const anchors: { key: string; selector?: string; text?: string }[] = [];
    for (const a of d.anchors as unknown[]) {
      if (!a || typeof a !== "object") return null;
      const r = a as Record<string, unknown>;
      if (!str(r.key, LIMITS.key)) return null;
      const out: { key: string; selector?: string; text?: string } = { key: r.key };
      if (r.selector !== undefined) { if (!str(r.selector, LIMITS.selector)) return null; out.selector = r.selector; }
      if (r.text !== undefined) { if (!str(r.text, LIMITS.text)) return null; out.text = r.text; }
      anchors.push(out);
    }
    return { t: "locate", id: d.id, anchors };
  }
  if (d.t === "report") return int(d.id) ? { t: "report", id: d.id } : null;
  if (d.t === "probe") return int(d.id) && Number.isFinite(d.x) && Number.isFinite(d.y) ? { t: "probe", id: d.id, x: d.x as number, y: d.y as number } : null;
  if (d.t === "step") {
    if (!int(d.id) || d.by !== 1 && d.by !== -1 || d.from !== null && !str(d.from, LIMITS.selector)) return null;
    return { t: "step", id: d.id, from: d.from, by: d.by };
  }
  return null;
}
