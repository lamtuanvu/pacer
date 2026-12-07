import { expect, test } from "bun:test";
import { BRIDGE_SOURCE } from "../src/canvas/bridge";
import {
  BRIDGE_INIT_TYPE, BRIDGE_VERSION, FRAME_MESSAGE_RATE, buildSelector, fromFrameSchema, parseToFrame, type ElementLike,
} from "../src/canvas/bridge-protocol";
import { anchorFromHit } from "../src/canvas/anchor";

// A tiny hand-written DOM: elements with a parent, children and an id; `count` resolves the selectors
// the builder asks about the way a document would.
interface FakeEl extends ElementLike { children: FakeEl[]; parentElement: FakeEl | null; textContent: string; nodeType: 1; getBoundingClientRect(): { left: number; top: number; width: number; height: number } }
function el(tagName: string, opts: { id?: string; text?: string } = {}, ...kids: FakeEl[]): FakeEl {
  const node: FakeEl = {
    tagName: tagName.toUpperCase(), id: opts.id ?? "", parentElement: null, children: kids, textContent: opts.text ?? "", nodeType: 1,
    getBoundingClientRect: () => ({ left: 10, top: 20, width: 30, height: 40 }),
  };
  for (const kid of kids) kid.parentElement = node;
  return node;
}
function walk(root: FakeEl, out: FakeEl[] = []): FakeEl[] { out.push(root); for (const k of root.children) walk(k, out); return out; }
function counter(root: FakeEl): (selector: string) => number {
  return selector => {
    const m = /^#(.+)$/.exec(selector);
    if (m) return walk(root).filter(e => e.id === m[1]).length;
    return 1; // path selectors built from nth-of-type are unique by construction
  };
}

test("the selector builder prefers a unique CSS-safe id", () => {
  const target = el("button", { id: "save" });
  const root = el("html", {}, el("head"), el("body", {}, el("div", {}, target)));
  expect(buildSelector(target, counter(root))).toBe("#save");
});

test("a duplicate or unsafe id falls back to an nth-of-type path", () => {
  const a = el("p", { id: "dup" }), b = el("p", { id: "dup" }), odd = el("span", { id: "1 bad" });
  const root = el("html", {}, el("head"), el("body", {}, a, b, odd));
  const count = counter(root);
  expect(buildSelector(b, count)).toBe("html > body:nth-of-type(1) > p:nth-of-type(2)");
  expect(buildSelector(odd, count)).toBe("html > body:nth-of-type(1) > span:nth-of-type(1)");
});

test("a path starts at the nearest unique ancestor id", () => {
  const li = el("li"), li2 = el("li");
  const root = el("html", {}, el("body", {}, el("ul", { id: "menu" }, li, li2)));
  expect(buildSelector(li2, counter(root))).toBe("#menu > li:nth-of-type(2)");
});

test("a selector over 512 characters is shortened to a unique tail or dropped, never truncated", () => {
  let leaf = el("em");
  let top = leaf;
  for (let i = 0; i < 120; i++) { const parent = el("section", {}, top); top = parent; }
  const root = el("html", {}, el("body", {}, top));
  const fallback = buildSelector(leaf, counter(root));
  expect(fallback).not.toBeNull();
  expect(fallback!.length).toBeLessThanOrEqual(512);
  expect(fallback!.endsWith("em:nth-of-type(1)")).toBe(true);
  expect(buildSelector(leaf, () => 2)).toBeNull();
});

test("a tag name that is not a plain element name yields no selector", () => {
  expect(buildSelector(el("svg:odd"), () => 1)).toBeNull();
});

test("parseToFrame validates host messages and drops extras", () => {
  expect(parseToFrame({ t: "pick", on: true, x: 1 })).toEqual({ t: "pick", on: true });
  expect(parseToFrame({ t: "pick", on: "yes" })).toBeNull();
  expect(parseToFrame({ t: "highlight", selector: null })).toEqual({ t: "highlight", selector: null });
  expect(parseToFrame({ t: "highlight", selector: "x".repeat(513) })).toBeNull();
  expect(parseToFrame({ t: "scroll", selector: "#a" })).toEqual({ t: "scroll", selector: "#a" });
  expect(parseToFrame({ t: "scroll" })).toBeNull();
  expect(parseToFrame({ t: "locate", id: 3, anchors: [{ key: "k", selector: "#a", text: "t", extra: 1 }] }))
    .toEqual({ t: "locate", id: 3, anchors: [{ key: "k", selector: "#a", text: "t" }] });
  expect(parseToFrame({ t: "locate", id: 1.5, anchors: [] })).toBeNull();
  expect(parseToFrame({ t: "locate", id: 1, anchors: Array.from({ length: 201 }, (_, i) => ({ key: String(i) })) })).toBeNull();
  expect(parseToFrame({ t: "locate", id: 1, anchors: [{ key: "k", text: "x".repeat(201) }] })).toBeNull();
  expect(parseToFrame({ t: "nope" })).toBeNull();
  expect(parseToFrame(null)).toBeNull();
  expect(parseToFrame("pick")).toBeNull();
});

const hit = { selector: "#a", text: "hello", rect: { x: 1, y: 2, w: 3, h: 4 } };

test("fromFrameSchema accepts every frame message and rejects extra keys and over-long strings", () => {
  const ok = [
    { t: "ready", v: 1, size: { w: 10, h: 20 } },
    { t: "hit", hit, point: { x: 1, y: 2 } },
    { t: "hit", hit: null, point: { x: 1, y: 2 } },
    { t: "located", id: 1, items: [{ key: "k", bySelector: hit, byText: null }] },
    { t: "resized", size: { w: 1, h: 2 } },
  ];
  for (const m of ok) expect(fromFrameSchema.safeParse(m).success).toBe(true);
  expect(fromFrameSchema.safeParse({ t: "resized", size: { w: 1, h: 2 }, extra: 1 }).success).toBe(false);
  expect(fromFrameSchema.safeParse({ t: "hit", hit: { ...hit, extra: 1 }, point: { x: 1, y: 2 } }).success).toBe(false);
  expect(fromFrameSchema.safeParse({ t: "hit", hit: { ...hit, selector: "x".repeat(513) }, point: { x: 1, y: 2 } }).success).toBe(false);
  expect(fromFrameSchema.safeParse({ t: "hit", hit: { ...hit, text: "x".repeat(201) }, point: { x: 1, y: 2 } }).success).toBe(false);
  expect(fromFrameSchema.safeParse({ t: "resized", size: { w: Infinity, h: 2 } }).success).toBe(false);
  const items = Array.from({ length: 201 }, (_, i) => ({ key: String(i), bySelector: null, byText: null }));
  expect(fromFrameSchema.safeParse({ t: "located", id: 1, items }).success).toBe(false);
  expect(fromFrameSchema.safeParse({ t: "located", id: 1, items: items.slice(0, 200) }).success).toBe(true);
  expect(fromFrameSchema.safeParse({ t: "located", id: 1, items: [{ key: "k", found: true, bySelector: null, byText: null }] }).success).toBe(false);
  expect(fromFrameSchema.safeParse({ t: "unknown" }).success).toBe(false);
});

test("the protocol constants", () => {
  expect(BRIDGE_VERSION).toBe(1);
  expect(BRIDGE_INIT_TYPE).toBe("pacer-canvas-init");
  expect(FRAME_MESSAGE_RATE).toBe(60);
});

test("BRIDGE_SOURCE is small, one IIFE, and uses no storage, network or cookie API", () => {
  expect(new TextEncoder().encode(BRIDGE_SOURCE).length).toBeLessThan(8 * 1024);
  expect(BRIDGE_SOURCE.startsWith("(function(){")).toBe(true);
  expect(BRIDGE_SOURCE.endsWith("})();")).toBe(true);
  expect(BRIDGE_SOURCE.toLowerCase()).not.toContain("</script");
  for (const word of ["fetch", "XMLHttpRequest", "localStorage", "sessionStorage", "document.cookie", "indexedDB", "WebSocket", "sendBeacon", "eval(", "new Function", "importScripts", "window.open", "innerHTML"]) {
    expect(BRIDGE_SOURCE).not.toContain(word);
  }
  expect(() => new Function(BRIDGE_SOURCE)).not.toThrow();
});

// Runs the real BRIDGE_SOURCE against a fake window and document.
function runBridge(opts: { top?: boolean } = {}) {
  const listeners = new Map<string, Set<(e: any) => void>>();
  const posted: any[] = [];
  const frames: (() => void)[] = [];
  const observers: (() => void)[] = [];
  const parent = { name: "parent" };
  const clicked = el("a", { id: "link", text: "  Read   more  " });
  const root = el("html", {}, el("body", {}, clicked));
  (root as any).scrollWidth = 300; (root as any).scrollHeight = 500;
  const doc: any = {
    documentElement: root, body: Object.assign(root.children[0]!, { getElementsByTagName: () => walk(root.children[0]!).slice(1) }),
    elementFromPoint: () => clicked,
    querySelectorAll: (s: string) => (s === "#link" ? [clicked] : []),
    querySelector: (s: string) => (s === "#link" ? clicked : null),
    createElement: () => ({ style: {}, remove() {} }),
  };
  const win: any = {
    parent: opts.top ? undefined : parent, pageXOffset: 0, pageYOffset: 0,
    addEventListener: (t: string, f: any) => { (listeners.get(t) ?? listeners.set(t, new Set()).get(t)!).add(f); },
    removeEventListener: (t: string, f: any) => { listeners.get(t)?.delete(f); },
    requestAnimationFrame: (f: () => void) => { frames.push(f); },
    ResizeObserver: class { constructor(cb: () => void) { observers.push(cb); } observe() {} },
  };
  if (opts.top) win.parent = win;
  class MessagePortFake { postMessage(m: unknown) { posted.push(structuredClone(m)); } }
  new Function("window", "document", "MessagePort", BRIDGE_SOURCE)(win, doc, MessagePortFake);
  const port: any = new MessagePortFake();
  const fire = (t: string, e: any) => { for (const f of [...(listeners.get(t) ?? [])]) f(e); };
  const stopped: unknown[] = [];
  const init = (over: Record<string, unknown> = {}) => fire("message", { isTrusted: true, source: parent, data: { t: "pacer-canvas-init", v: 1 }, ports: [port], stopImmediatePropagation: () => stopped.push(over), ...over });
  const toFrame = (m: unknown) => port.onmessage({ data: m });
  return { stopped, observers, win, doc, listeners, posted, frames, parent, port, fire, init, toFrame, clicked };
}

test("the bridge accepts only the first init from the parent window and hides it from the board", () => {
  const b = runBridge();
  b.init({ source: {} });                       // not the parent: ignored
  b.init({ isTrusted: false });                  // synthetic: ignored
  b.init({ data: { t: "pacer-canvas-init", v: 2 } });
  expect(b.stopped).toEqual([]);
  expect(b.posted).toEqual([]);
  expect(b.port.onmessage).toBeUndefined();
  b.init();
  expect(b.posted).toEqual([{ t: "ready", v: 1, size: { w: 300, h: 500 } }]);
  expect(typeof b.port.onmessage).toBe("function");
  const second = { onmessage: undefined as unknown };
  b.init({ ports: [second] });
  expect(second.onmessage).toBeUndefined();
  // Every init from the parent is hidden from the board's own listeners, the first and the later ones.
  expect(b.stopped.length).toBe(2);
  b.init({ source: {} });
  expect(b.stopped.length).toBe(2);
});

test("a top-level document never accepts an init, even from itself", () => {
  const b = runBridge({ top: true });
  b.fire("message", { isTrusted: true, source: b.win, data: { t: "pacer-canvas-init", v: 1 }, ports: [b.port] });
  expect(b.posted).toEqual([]);
});

test("pick mode reports the element under the pointer and suppresses the click", () => {
  const b = runBridge();
  b.init();
  b.posted.length = 0;
  b.toFrame({ t: "pick", on: true });
  const calls: string[] = [];
  const ev = { isTrusted: true, clientX: 5, clientY: 6, preventDefault: () => calls.push("default"), stopPropagation: () => calls.push("stop"), stopImmediatePropagation: () => calls.push("stopNow") };
  b.fire("click", ev);
  expect(calls).toEqual(["default", "stop", "stopNow"]);
  expect(b.posted).toEqual([{ t: "hit", hit: { selector: "#link", text: "Read more", rect: { x: 10, y: 20, w: 30, h: 40 } }, point: { x: 5, y: 6 } }]);
  expect(fromFrameSchema.safeParse(b.posted[0]).success).toBe(true);
  b.posted.length = 0;
  b.fire("click", { ...ev, isTrusted: false });
  expect(b.posted).toEqual([]);
  b.toFrame({ t: "pick", on: false });
  expect(b.listeners.get("click")!.size).toBe(0);
});

test("locate answers per key with a selector hit and a text hit", () => {
  const b = runBridge();
  b.init();
  b.posted.length = 0;
  b.toFrame({ t: "locate", id: 7, anchors: [{ key: "a", selector: "#link", text: "Read more" }, { key: "b", selector: "#gone" }] });
  const reply = b.posted[0];
  expect(reply.t).toBe("located");
  expect(reply.id).toBe(7);
  expect(reply.items[0].bySelector.selector).toBe("#link");
  expect(reply.items[0].byText.selector).toBe("#link");
  expect(reply.items[1]).toEqual({ key: "b", bySelector: null, byText: null });
  expect(fromFrameSchema.safeParse(reply).success).toBe(true);
});

test("resized is sent at most once per animation frame and only when the size changed", () => {
  const b = runBridge();
  b.init();
  b.posted.length = 0;
  (b.doc.documentElement as any).scrollHeight = 900;
  for (let i = 0; i < 50; i++) b.observers[0]!();
  expect(b.frames.length).toBe(1);
  b.frames.shift()!();
  expect(b.posted).toEqual([{ t: "resized", size: { w: 300, h: 900 } }]);
  b.observers[0]!();
  b.frames.shift()!();
  expect(b.posted.length).toBe(1);
});

test("anchorFromHit drops a selector over the limit instead of truncating it", () => {
  const where = { view: "base", file: "a.html", board: "a" };
  const long = { selector: "x".repeat(513), text: "hi", rect: { x: 0, y: 0, w: 10, h: 10 } };
  const dropped = anchorFromHit(where, long, { x: 5, y: 5 });
  expect(dropped.selector).toBeUndefined();
  expect(dropped.text).toBe("hi");
  expect(dropped.relX).toBe(0.5);
  const kept = anchorFromHit(where, { ...long, selector: "x".repeat(512) }, { x: 5, y: 5 });
  expect(kept.selector).toHaveLength(512);
});
