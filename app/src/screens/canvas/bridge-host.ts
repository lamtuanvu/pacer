/**
 * The canvas page's end of the bridge into one board frame. The board is untrusted: it may flood, forge or keep the
 * port for itself. So every mount gets a fresh port and a page the frame goes to by itself gets none, all messages count
 * against one rate limit and are validated, and a board is only ever heard in answer to a question asked here. What it says is geometry and short text, nothing more.
 */
import { z } from "zod";
import { locate as resolve, type Anchor, type ElementHit, type Located } from "@pacer/view-model/canvas/anchor";
import { BRIDGE_INIT_TYPE, BRIDGE_VERSION, FRAME_MESSAGE_RATE, fromFrameSchema, LOCATE_MAX, type ToFrame } from "@pacer/protocol-schema/client/canvas/bridge-protocol";
import { REPORT, type LayoutReport } from "@pacer/protocol-schema/client/canvas/report-schema";

// The app's CSP forbids the code zod would generate for speed.
z.config({ jitless: true });

/** How long a board has to answer a question about its elements. */
export const ANSWER_MS = 400;
/** Lookups a board may leave unanswered before the oldest is forgotten. */
const PENDING_MAX = 50;

type Point = { x: number; y: number };
type Size = { w: number; h: number };
export interface FrameEvents {
  /** The board's document answered: anchors can be located in it. */
  ready(size: Size): void;
  located(items: { key: string; at: Located }[]): void;
  size(size: Size): void;
  scroll(at: Point): void;
  /** The frame went to another page (a link between boards, say): it is not this board any more, and gets no port. */
  left(): void;
}
export interface FrameBridge {
  /** In pick mode the board does not react to clicks. */
  pick(on: boolean): void;
  /** The element at a point of the frame's viewport; null is the board itself, undefined no answer. */
  probe(at: Point): Promise<ElementHit | null | undefined>;
  /** The next or previous element in reading order; null past the last one, undefined no answer. */
  step(from: string | null, by: 1 | -1): Promise<ElementHit | null | undefined>;
  locate(anchors: { key: string; anchor: Anchor }[]): void;
  /** Outlines one element of the board, named by its selector; null clears it. */
  highlight(selector: string | null): void;
  /** The board's computed layout, one at a time; undefined when it did not give a valid one. A board may never answer: the caller keeps the time and calls `close`. */
  report(): Promise<Pick<LayoutReport, "truncated" | "elements" | "pageBackground"> | undefined>;
  close(): void;
}

export function connectFrame(iframe: HTMLIFrameElement, on: FrameEvents, now: () => number = () => performance.now()): FrameBridge {
  let port: MessagePort | null = null, own: Window | null = null, picking = false, ids = 0, from = -Infinity, heard = 0;
  const asked = new Map<number, (hit: ElementHit | null | undefined) => void>();
  const lookups = new Map<number, Map<string, Anchor>>();
  let report: { id: number; seq: number; elements: LayoutReport["elements"]; done(truncated?: boolean, pageBackground?: string): void } | null = null;

  const post = (m: ToFrame) => { port?.postMessage(m); };
  const hangUp = () => {
    if (port) { port.onmessage = null; port.close(); port = null; }
    for (const answer of asked.values()) answer(undefined);
    asked.clear();
    lookups.clear();
    report?.done();
  };
  const hear = (data: unknown) => {
    const t = now();
    if (t - from >= 1000) { from = t; heard = 0; }
    if (++heard > FRAME_MESSAGE_RATE) return;
    const parsed = fromFrameSchema.safeParse(data);
    if (!parsed.success) { if (report && (data as { t?: unknown } | null)?.t === "report") report.done(); return; }
    const m = parsed.data;
    switch (m.t) {
      case "ready": on.ready(m.size); break;
      case "resized": on.size(m.size); break;
      case "scrolled": on.scroll({ x: m.x, y: m.y }); break;
      case "element": asked.get(m.id)?.(m.hit); break;
      case "located": {
        const anchors = lookups.get(m.id);
        if (!lookups.delete(m.id)) break;
        on.located(m.items.flatMap(item => {
          const anchor = anchors!.get(item.key);
          return anchor ? [{ key: item.key, at: resolve(anchor, { bySelector: () => item.bySelector, byText: () => item.byText }) }] : [];
        }));
        break;
      }
      case "report":
        if (report?.id !== m.id) break;
        // A gap is a chunk the rate limit dropped.
        if (m.seq !== report.seq++ || report.elements.push(...m.elements) > REPORT.elements) report.done();
        else if (m.last) report.done(m.truncated, m.pageBackground);
        break;
      // "hit": a click the board reports by itself. A board could invent one, so the page finds its own clicks and probes.
    }
  };
  const ask = (message: (id: number) => ToFrame): Promise<ElementHit | null | undefined> => new Promise(done => {
    if (!port) return done(undefined);
    const id = ++ids;
    const timer = setTimeout(() => answer(undefined), ANSWER_MS);
    const answer = (hit: ElementHit | null | undefined) => { clearTimeout(timer); asked.delete(id); done(hit); };
    asked.set(id, answer);
    post(message(id));
  });
  // The first load is the board's own page. A later one in the same window is where the board went by itself; only
  // putting the frame back in the page, which loads its own address again, gives it a new window.
  const onLoad = () => {
    hangUp();
    if (own && own === iframe.contentWindow) { on.left(); return; }
    own = iframe.contentWindow;
    const channel = new MessageChannel(), mine = channel.port1;
    port = mine;
    mine.onmessage = e => { if (port === mine) hear(e.data); };
    // The frame's origin is opaque, so there is no origin to name; the window is this frame's own.
    iframe.contentWindow?.postMessage({ t: BRIDGE_INIT_TYPE, v: BRIDGE_VERSION }, "*", [channel.port2]);
    if (picking) post({ t: "pick", on: true });
  };
  iframe.addEventListener("load", onLoad);

  return {
    pick(value) { if (value !== picking) { picking = value; post({ t: "pick", on: value }); } },
    probe: at => ask(id => ({ t: "probe", id, x: at.x, y: at.y })),
    step: (selector, by) => ask(id => ({ t: "step", id, from: selector, by })),
    report: () => new Promise(answer => {
      if (!port || report) return answer(undefined);
      const id = ++ids, elements: LayoutReport["elements"] = [];
      report = { id, seq: 0, elements, done(truncated, pageBackground) {
        report = null;
        answer(truncated === undefined ? undefined : { truncated, elements, ...(pageBackground ? { pageBackground } : {}) });
      } };
      post({ t: "report", id });
    }),
    highlight(selector) { post({ t: "highlight", selector }); },
    locate(anchors) {
      if (!port) return;
      for (let i = 0; i < anchors.length; i += LOCATE_MAX) {
        const lot = anchors.slice(i, i + LOCATE_MAX), id = ++ids;
        lookups.set(id, new Map(lot.map(a => [a.key, a.anchor])));
        if (lookups.size > PENDING_MAX) lookups.delete(lookups.keys().next().value!);
        post({ t: "locate", id, anchors: lot.map(({ key, anchor: a }) => ({ key, ...(a.selector ? { selector: a.selector } : {}), ...(a.text ? { text: a.text } : {}) })) });
      }
    },
    close() { iframe.removeEventListener("load", onLoad); hangUp(); },
  };
}
