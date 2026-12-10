import { expect, test } from "bun:test";
import { BRIDGE_SOURCE } from "../src/canvas/bridge";
import {
  BRIDGE_INIT_TYPE, BRIDGE_VERSION, FRAME_MESSAGE_RATE, buildSelector, fromFrameSchema, parseToFrame, type ElementLike,
} from "../src/canvas/bridge-protocol";
import { anchorFromHit, SELECTOR_MAX, TEXT_MAX } from "../src/canvas/anchor";
import { LIMITS, KEY_MAX, LOCATE_MAX } from "../src/canvas/bridge-protocol";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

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
  expect(parseToFrame({ t: "report", id: 2, x: 1 })).toEqual({ t: "report", id: 2 });
  expect(parseToFrame({ t: "report", id: "2" })).toBeNull();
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
  const chunk = { t: "report", id: 1, seq: 0, last: true, truncated: false, elements: [] };
  expect(fromFrameSchema.safeParse(chunk).success).toBe(true);
  expect(fromFrameSchema.safeParse({ ...chunk, pageBackground: "rgb(18, 18, 18)" }).success).toBe(true);
  expect(fromFrameSchema.safeParse({ ...chunk, pageBackground: "x".repeat(201) }).success).toBe(false);
  expect(fromFrameSchema.safeParse({ t: "unknown" }).success).toBe(false);
});

test("the protocol constants", () => {
  expect(BRIDGE_VERSION).toBe(1);
  expect(BRIDGE_INIT_TYPE).toBe("pacer-canvas-init");
  expect(FRAME_MESSAGE_RATE).toBe(60);
});

test("BRIDGE_SOURCE is small, one IIFE, and uses no storage, network or cookie API", () => {
  expect(new TextEncoder().encode(BRIDGE_SOURCE).length).toBeLessThan(16 * 1024);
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
  const ev = { type: "click", isTrusted: true, clientX: 5, clientY: 6, preventDefault: () => calls.push("default"), stopPropagation: () => calls.push("stop"), stopImmediatePropagation: () => calls.push("stopNow") };
  b.fire("click", ev);
  expect(calls).toEqual(["default", "stop", "stopNow"]);
  expect(b.posted).toEqual([{ t: "hit", hit: { selector: "#link", text: "Read more", rect: { x: 10, y: 20, w: 30, h: 40 } }, point: { x: 5, y: 6 } }]);
  expect(fromFrameSchema.safeParse(b.posted[0]).success).toBe(true);
  b.posted.length = 0;
  b.fire("click", { ...ev, isTrusted: false });
  expect(b.posted).toEqual([]);
  // pointerdown and mousedown are suppressed too, but report nothing.
  for (const type of ["pointerdown", "mousedown"]) {
    const seen: string[] = [];
    b.fire(type, { ...ev, type, preventDefault: () => seen.push("default"), stopPropagation: () => seen.push("stop"), stopImmediatePropagation: () => seen.push("stopNow") });
    expect(seen).toEqual(["default", "stop", "stopNow"]);
    b.fire(type, { ...ev, type, isTrusted: false, preventDefault: () => seen.push("bad") });
    expect(seen).not.toContain("bad");
  }
  expect(b.posted).toEqual([]);
  b.toFrame({ t: "pick", on: false });
  for (const type of ["click", "pointerdown", "mousedown"]) expect(b.listeners.get(type)!.size).toBe(0);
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

test("limits live in one place and BRIDGE_SOURCE embeds the same numbers", () => {
  expect(LIMITS).toEqual({ selector: SELECTOR_MAX, text: TEXT_MAX, items: LOCATE_MAX, key: KEY_MAX });
  expect(LIMITS).toEqual({ selector: 512, text: 200, items: 200, key: 128 });
  expect(BRIDGE_SOURCE).toContain(`var LIMITS=${JSON.stringify(LIMITS)};`);
  // The schema rejects exactly at the shared limits.
  const h = (n: number) => ({ t: "hit", hit: { selector: "x".repeat(n), text: "", rect: { x: 0, y: 0, w: 1, h: 1 } }, point: { x: 0, y: 0 } });
  expect(fromFrameSchema.safeParse(h(LIMITS.selector)).success).toBe(true);
  expect(fromFrameSchema.safeParse(h(LIMITS.selector + 1)).success).toBe(false);
  // The embedded parser uses the same limit.
  expect(parseToFrame({ t: "scroll", selector: "x".repeat(LIMITS.selector) })).not.toBeNull();
  expect(parseToFrame({ t: "scroll", selector: "x".repeat(LIMITS.selector + 1) })).toBeNull();
});

test("BRIDGE_SOURCE is built from plain function text with the expected names", () => {
  expect(BRIDGE_SOURCE).toContain("var buildSelector=function buildSelector(");
  expect(BRIDGE_SOURCE).toContain("var parseToFrame=function parseToFrame(");
  expect(BRIDGE_SOURCE).not.toContain("__name(");
  expect(BRIDGE_SOURCE).not.toContain("__require");
  expect(BRIDGE_SOURCE).not.toContain("import(");
});

test("the release build does not minify or keep names (the script is built from Function.toString)", () => {
  // A minifier or keep-names pass would rewrite the helper source text that BRIDGE_SOURCE embeds.
  const build = readFileSync(join(import.meta.dir, "..", "scripts", "release", "build.ts"), "utf8");
  for (const flag of ["--minify", "--keep-names", "minify-identifiers"]) expect(build).not.toContain(flag);
});

test("a bundled copy of bridge.ts still yields a working BRIDGE_SOURCE", async () => {
  const dir = mkdtempSync(join(tmpdir(), "bridge-build-"));
  writeFileSync(join(dir, "entry.ts"), `import { BRIDGE_SOURCE } from ${JSON.stringify(join(import.meta.dir, "..", "src", "canvas", "bridge.ts"))};\nexport { BRIDGE_SOURCE };\n`);
  const out = await Bun.build({ entrypoints: [join(dir, "entry.ts")], target: "bun", outdir: dir });
  expect(out.success).toBe(true);
  const built = (await import(join(dir, "entry.js"))).BRIDGE_SOURCE as string;
  expect(built).toBe(BRIDGE_SOURCE);
  expect(() => new Function(built)).not.toThrow();
});

test("locate reads a bounded amount of text from a large board", () => {
  const b = runBridge();
  b.init();
  b.posted.length = 0;
  let reads = 0;
  const kids = Array.from({ length: 6000 }, () => {
    const k = el("p");
    Object.defineProperty(k, "textContent", { get: () => { reads++; return "filler"; } });
    return k;
  });
  const huge = el("div");
  Object.defineProperty(huge, "textContent", { get: () => { reads++; return "needle ".repeat(5000); } });
  const body = b.doc.body as FakeEl;
  body.children = [huge, ...kids];
  (body as any).getElementsByTagName = () => [huge, ...kids];
  for (const k of body.children) k.parentElement = body;
  b.toFrame({ t: "locate", id: 1, anchors: [{ key: "a", text: "needle" }, { key: "b", text: "absent" }] });
  const items = b.posted[0].items;
  expect(items[0].byText).toBeNull(); // an element over 10 000 characters is never a match
  expect(items[1].byText).toBeNull();
  expect(reads).toBeLessThanOrEqual(2 * 2001);
});

test("probe names the element at a point, and the bare board as none", () => {
  const b = runBridge();
  b.init();
  b.posted.length = 0;
  b.toFrame({ t: "probe", id: 4, x: 5, y: 6 });
  expect(b.posted[0]).toMatchObject({ t: "element", id: 4, hit: { selector: "#link" } });
  b.doc.elementFromPoint = () => b.doc.body;
  b.toFrame({ t: "probe", id: 5, x: 5, y: 6 });
  expect(b.posted[1]).toEqual({ t: "element", id: 5, hit: null });
  for (const m of b.posted) expect(fromFrameSchema.safeParse(m).success).toBe(true);
});

test("step walks visible elements with their own text or a control role, both ways, and ends with none", () => {
  const b = runBridge();
  const text = (data: string) => ({ nodeType: 3, data, nextSibling: null });
  const wrap = el("div", { id: "wrap" }), title = Object.assign(el("h1", { id: "title" }), { firstChild: text("Hello") });
  const style = Object.assign(el("style", { id: "css" }), { firstChild: text("a{}") });
  const hidden = Object.assign(el("p", { id: "hidden" }), { firstChild: text("x"), getBoundingClientRect: () => ({ left: 0, top: 0, width: 0, height: 0 }) });
  const button = el("button", { id: "go" });
  const els = [wrap, title, style, hidden, button];
  (b.doc.body as any).getElementsByTagName = () => els;
  b.doc.querySelector = (s: string) => els.find(e => `#${e.id}` === s) ?? null;
  b.doc.querySelectorAll = (s: string) => els.filter(e => `#${e.id}` === s);
  b.win.innerHeight = 600;
  b.init();
  b.posted.length = 0;
  const ask = (from: string | null, by: 1 | -1) => { b.toFrame({ t: "step", id: 1, from, by }); const m = b.posted.at(-1); expect(fromFrameSchema.safeParse(m).success).toBe(true); return m.hit?.selector ?? null; };
  expect(ask(null, 1)).toBe("#title");
  expect(ask("#title", 1)).toBe("#go");
  expect(ask("#go", 1)).toBeNull();
  expect(ask(null, -1)).toBe("#go");
  expect(ask("#go", -1)).toBe("#title");
  expect(ask("#title", -1)).toBeNull();
  expect(ask("#removed", 1)).toBe("#title");
});

test("the frame reports where it is scrolled to, at most every 50 ms", async () => {
  const b = runBridge();
  b.init();
  b.posted.length = 0;
  b.win.pageYOffset = 120;
  for (let i = 0; i < 20; i++) b.fire("scroll", {});
  await new Promise(r => setTimeout(r, 80));
  expect(b.posted).toEqual([{ t: "scrolled", x: 0, y: 120 }]);
  expect(fromFrameSchema.safeParse(b.posted[0]).success).toBe(true);
});

test("probe and step are validated and bounded like the other messages", () => {
  expect(parseToFrame({ t: "probe", id: 1, x: 2, y: 3, z: 4 })).toEqual({ t: "probe", id: 1, x: 2, y: 3 });
  expect(parseToFrame({ t: "probe", id: 1, x: NaN, y: 3 })).toBeNull();
  expect(parseToFrame({ t: "probe", id: 1.5, x: 1, y: 3 })).toBeNull();
  expect(parseToFrame({ t: "step", id: 1, from: null, by: 1 })).toEqual({ t: "step", id: 1, from: null, by: 1 });
  expect(parseToFrame({ t: "step", id: 1, from: "x".repeat(513), by: 1 })).toBeNull();
  expect(parseToFrame({ t: "step", id: 1, from: "#a", by: 2 })).toBeNull();
  expect(fromFrameSchema.safeParse({ t: "element", id: 1, hit, extra: 1 }).success).toBe(false);
  expect(fromFrameSchema.safeParse({ t: "element", id: 1, hit: { ...hit, selector: "x".repeat(513) } }).success).toBe(false);
  expect(fromFrameSchema.safeParse({ t: "scrolled", x: Infinity, y: 0 }).success).toBe(false);
});

/** Gives the fake board elements with a computed style, as a browser would. */
function reportable(b: ReturnType<typeof runBridge>, els: FakeEl[], styles: (e: FakeEl) => Record<string, string> = () => ({})) {
  for (const e of els) Object.assign(e, { getAttribute: (k: string) => (e as any).attrs?.[k] ?? (k === "id" ? e.id || null : null), getClientRects: () => [1], querySelector: () => null, scrollWidth: 30, clientWidth: 30, scrollHeight: 40, clientHeight: 40, tabIndex: -1, ...(e as any).over });
  b.doc.querySelectorAll = (s: string) => s === "*" ? els : els.filter(e => `#${e.id}` === s);
  b.win.getComputedStyle = (e: FakeEl) => ({ color: "rgb(1, 2, 3)", backgroundColor: "rgb(255, 255, 255)", backgroundImage: "none", fontFamily: "Arial", fontSize: "16px", fontWeight: "400", lineHeight: "normal",
    borderTopLeftRadius: "4px", borderTopRightRadius: "4px", borderBottomRightRadius: "4px", borderBottomLeftRadius: "50%", paddingTop: "1px", paddingRight: "2px", paddingBottom: "3px", paddingLeft: "4px",
    display: "block", visibility: "visible", overflowX: "visible", overflowY: "visible", ...styles(e) });
}
async function reported(b: ReturnType<typeof runBridge>) {
  b.posted.length = 0;
  b.toFrame({ t: "report", id: 9 });
  for (let i = 0; i < 500 && !b.posted.at(-1)?.last; i++) await new Promise(r => setTimeout(r, 10));
  for (const m of b.posted) expect(fromFrameSchema.safeParse(m).error?.issues ?? []).toEqual([]);
  expect(b.posted.map(m => m.seq)).toEqual(b.posted.map((_, i) => i));
  return b.posted as { elements: any[]; truncated: boolean; last: boolean }[];
}

test("a report gives each element's computed style, overflow and accessible name", async () => {
  const b = runBridge();
  const save = el("button", { id: "save", text: "  Save  now " }), box = el("div"), hidden = el("p", { id: "hidden" }), pic = el("svg"), path = el("path", {}, );
  Object.assign(save, { firstChild: { nodeType: 3, data: "  Save  now ", nextSibling: null }, over: { tabIndex: 0 } });
  Object.assign(box, { over: { scrollWidth: 90 }, attrs: { role: "Tooltip x", "aria-label": "Box" } });
  Object.assign(hidden, { over: {} });
  Object.assign(path, { ownerSVGElement: pic });
  const root = el("html", {}, el("body", {}, save, box, hidden, pic));
  reportable(b, [...walk(root), path], (e): Record<string, string> => e === box ? { overflowX: "hidden", display: "flex", flexDirection: "row", columnGap: "8px", backgroundImage: 'url("http://127.0.0.1/canvas-preview/secret/a.png")' } : e === hidden ? { visibility: "hidden" } : {});
  b.init();
  const chunks = await reported(b);
  expect(chunks).toHaveLength(1);
  expect(chunks[0]).toMatchObject({ last: true, truncated: false });
  const by = new Map(chunks[0]!.elements.map(e => [e.selector, e]));
  expect([...by.keys()]).toEqual(["html", "html > body", "#save", "html > body > div", "html > body > svg"]);
  expect(by.get("#save")).toEqual({ selector: "#save", tag: "button", rect: { x: 10, y: 20, w: 30, h: 40 }, text: "Save now", color: "rgb(1, 2, 3)", background: "rgb(255, 255, 255)",
    fontFamily: "Arial", fontSize: 16, fontWeight: 400, lineHeight: 19.2, radius: [4, 4, 4, 15], padding: [1, 2, 3, 4], gap: null, overflowX: false, overflowY: false, clipped: false,
    role: "button", name: "Save now", focusable: true, href: null });
  expect(by.get("html > body > div")).toMatchObject({ overflowX: true, overflowY: false, clipped: true, gap: 8, role: "tooltip", name: "Box", background: "rgb(255, 255, 255) url()" });
  expect(JSON.stringify(chunks)).not.toContain("secret");
});

test("any zero-alpha colour on the root is clear, an opaque one that merely ends in 0 is not (page colour)", async () => {
  const BODY_BG = "rgb(9, 8, 7)";
  const pageOf = async (rootBg: string) => {
    const b = runBridge();
    const html = b.doc.documentElement as FakeEl, body = b.doc.body as FakeEl;
    reportable(b, [html, body], e => ({ backgroundColor: e === html ? rootBg : BODY_BG }));
    b.init();
    const chunks = await reported(b);
    return (chunks.at(-1) as unknown as { pageBackground?: string }).pageBackground;
  };
  for (const clear of ["rgba(0, 0, 0, 0)", "transparent", "oklch(0 0 0 / 0)", "color(srgb 0 0 0 / 0)", "lab(50 20 20 / 0)", "hsla(0, 0%, 0%, 0)", ""]) expect(await pageOf(clear)).toBe(BODY_BG);
  // Opaque or part-transparent colours stand for the page; "rgb(255, 200, 0)" has a zero blue channel, not a zero alpha.
  for (const solid of ["rgb(255, 200, 0)", "rgba(0, 0, 0, 0.5)", "oklch(0.5 0.1 90)", "oklch(0 0 0 / 0.5)", "color(srgb 1 0.8 0)"]) expect(await pageOf(solid)).toBe(solid);
});

test("a board of 6000 elements yields 5000, truncated, in chunks of at most 200 the host's rate limit lets through", async () => {
  const b = runBridge();
  const kids = Array.from({ length: 6000 }, () => el("p")), root = el("html", {}, el("body", {}, ...kids));
  reportable(b, walk(root));
  b.init();
  const start = performance.now();
  const chunks = await reported(b), took = performance.now() - start;
  expect(chunks.reduce((n, c) => n + c.elements.length, 0)).toBe(5000);
  expect(Math.max(...chunks.map(c => c.elements.length))).toBe(200);
  expect(chunks.map(c => c.truncated)).toEqual([...Array(chunks.length - 1).fill(false), true]);
  expect(chunks.length / Math.max(1, took / 1000)).toBeLessThan(FRAME_MESSAGE_RATE);
  expect(chunks[1]!.elements[0].selector).toMatch(/^html > body > p:nth-of-type\(\d+\)$/);
}, 20000);

test("a board that keeps growing and scrolling while it reports sends nothing else until it is done", async () => {
  const b = runBridge();
  const root = el("html", {}, el("body", {}, ...Array.from({ length: 1000 }, () => el("p"))));
  reportable(b, walk(root));
  b.init();
  let h = 500;
  const timer = setInterval(() => { (b.doc.documentElement as any).scrollHeight = ++h; b.observers[0]!(); for (const f of b.frames.splice(0)) f(); b.fire("scroll", {}); }, 5);
  b.fire("scroll", {}); // one is waiting to be sent when the report starts
  try {
    b.posted.length = 0;
    b.toFrame({ t: "report", id: 9 });
    while (!b.posted.some(m => m.last)) await new Promise(r => setTimeout(r, 5));
  } finally { clearInterval(timer); }
  const sent = b.posted.slice(0, b.posted.findIndex(m => m.last) + 1);
  expect(new Set(sent.map(m => m.t))).toEqual(new Set(["report"]));
  expect(sent.length).toBeGreaterThan(3);
  expect(sent.flatMap(m => m.elements)).toHaveLength(1002);
  await new Promise(r => setTimeout(r, 80)); // a scroll that was waiting
  (b.doc.documentElement as any).scrollHeight = ++h;
  // The host still learns the size it ended with.
  b.observers[0]!();
  for (const f of b.frames.splice(0)) f();
  expect(b.posted.at(-1)).toEqual({ t: "resized", size: { w: 300, h } });
}, 20000);

test("large elements stay under the report's and a chunk's size", async () => {
  const b = runBridge();
  const kids = Array.from({ length: 4000 }, () => Object.assign(el("p"), { firstChild: { nodeType: 3, data: "x".repeat(500), nextSibling: null } }));
  reportable(b, walk(el("html", {}, el("body", {}, ...kids))), () => ({ fontFamily: "f".repeat(500) }));
  b.init();
  const chunks = await reported(b), size = (v: unknown) => JSON.stringify(v).length;
  expect(chunks.at(-1)!.truncated).toBe(true);
  expect(size(chunks.flatMap(c => c.elements))).toBeLessThanOrEqual(2.1 * 1024 * 1024);
  for (const c of chunks) expect(size(c.elements)).toBeLessThan(140 * 1024);
}, 20000);

test("a board with a shadow root reports itself incomplete", async () => {
  const b = runBridge();
  reportable(b, walk(el("html", {}, el("body", {}, Object.assign(el("x-card"), { shadowRoot: {} })))));
  b.init();
  expect((await reported(b)).at(-1)!.truncated).toBe(true);
});
