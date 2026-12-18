/** The canvas page's side of the board bridge: a board is untrusted, so this is where its messages are checked. */
import { expect, test } from "bun:test";
import { connectFrame, type FrameBridge } from "../app/src/screens/canvas/bridge-host";
import { BRIDGE_INIT_TYPE, FRAME_MESSAGE_RATE } from "../src/canvas/bridge-protocol";
import type { Anchor } from "../src/canvas/anchor";
import { uiHref } from "../app/src/data/actions";

const wait = (ms = 15) => new Promise(r => setTimeout(r, ms));
const hit = { selector: "#save", text: "Save", rect: { x: 10, y: 20, w: 100, h: 40 } };
const anchor = (over: Partial<Anchor> = {}): Anchor => ({ board: "a", view: "base", file: "a.html", boardX: 5, boardY: 6, ...over });

/** A fake iframe whose document takes the port, as the bridge script does. */
function frame() {
  const listeners = new Set<() => void>();
  const docs: { data: unknown; target: string; port: MessagePort; got: any[] }[] = [];
  const iframe = {
    addEventListener: (t: string, f: () => void) => { if (t === "load") listeners.add(f); },
    removeEventListener: (_t: string, f: () => void) => { listeners.delete(f); },
    contentWindow: { postMessage(data: unknown, target: string, ports: MessagePort[]) {
      const doc = { data, target, port: ports[0]!, got: [] as any[] };
      doc.port.onmessage = e => { doc.got.push(e.data); };
      docs.push(doc);
    } },
  };
  const events: any[] = [];
  let bridge!: FrameBridge;
  const clock = { now: 0 };
  const connect = () => (bridge = connectFrame(iframe as never, {
    ready: s => events.push(["ready", s]), located: items => events.push(["located", items]), size: s => events.push(["size", s]), scroll: p => events.push(["scroll", p]), left: () => events.push(["left"]),
  }, () => clock.now));
  return { iframe, docs, events, connect, clock, listeners, load: () => { for (const f of [...listeners]) f(); }, get bridge() { return bridge; } };
}

test("a page loaded by the frame itself gets no port, and the old one is closed", async () => {
  const f = frame();
  f.connect();
  expect(f.docs).toHaveLength(0);
  f.load();
  expect(f.docs).toHaveLength(1);
  expect(f.docs[0]!.data).toEqual({ t: BRIDGE_INIT_TYPE, v: 1 });
  const answer = f.bridge.probe({ x: 1, y: 1 });
  f.load(); // the board followed a link
  expect(f.docs).toHaveLength(1);
  expect(await answer).toBeUndefined();
  f.docs[0]!.port.postMessage({ t: "resized", size: { w: 1, h: 1 } });
  await wait();
  expect(f.events).toEqual([["left"]]);
});

test("a frame put back in the page loads its own board in a new window, with a new port", async () => {
  const f = frame();
  f.connect();
  f.load();
  f.bridge.pick(true);
  f.iframe.contentWindow = { ...f.iframe.contentWindow };
  f.load();
  expect(f.docs).toHaveLength(2);
  f.docs[0]!.port.postMessage({ t: "resized", size: { w: 1, h: 1 } });
  f.docs[1]!.port.postMessage({ t: "resized", size: { w: 2, h: 2 } });
  await wait();
  expect(f.events).toEqual([["size", { w: 2, h: 2 }]]);
  // The new document is put in pick mode too.
  expect(f.docs[1]!.got).toEqual([{ t: "pick", on: true }]);
});

test("close ends the conversation: no later load hands over a port and nothing is forwarded", async () => {
  const f = frame();
  f.connect();
  f.load();
  f.bridge.close();
  f.docs[0]!.port.postMessage({ t: "resized", size: { w: 1, h: 1 } });
  f.load();
  await wait();
  expect(f.docs).toHaveLength(1);
  expect(f.events).toEqual([]);
  expect(f.listeners.size).toBe(0);
  expect(await f.bridge.probe({ x: 1, y: 1 })).toBeUndefined();
});

test("messages that fail the schema are dropped", async () => {
  const f = frame();
  f.connect();
  f.load();
  const send = (m: unknown) => f.docs[0]!.port.postMessage(m);
  for (const m of [null, "x", { t: "nope" }, { t: "resized", size: { w: Infinity, h: 1 } }, { t: "resized", size: { w: 1, h: 1 }, extra: 1 },
    { t: "scrolled", x: "0", y: 0 }, { t: "element", id: 1, hit: { ...hit, text: "x".repeat(201) } }]) send(m);
  await wait();
  expect(f.events).toEqual([]);
});

test("a flooding board is cut off at 60 messages a second, junk included", async () => {
  const f = frame();
  f.connect();
  f.load();
  for (let i = 0; i < 30; i++) f.docs[0]!.port.postMessage("junk");
  for (let i = 0; i < 500; i++) f.docs[0]!.port.postMessage({ t: "resized", size: { w: i, h: 1 } });
  await wait(40);
  expect(f.events).toHaveLength(FRAME_MESSAGE_RATE - 30);
  // A reload does not buy a fresh allowance.
  f.iframe.contentWindow = { ...f.iframe.contentWindow };
  f.load();
  f.docs[1]!.port.postMessage({ t: "resized", size: { w: 1, h: 1 } });
  await wait();
  expect(f.events).toHaveLength(FRAME_MESSAGE_RATE - 30);
  f.clock.now = 1001;
  f.docs[1]!.port.postMessage({ t: "resized", size: { w: 7, h: 1 } });
  await wait();
  expect(f.events.at(-1)).toEqual(["size", { w: 7, h: 1 }]);
});

test("a board cannot volunteer an element: hits nobody asked for, and answers with a wrong or used id, do nothing", async () => {
  const f = frame();
  f.connect();
  f.load();
  const { port, got } = f.docs[0]!;
  port.postMessage({ t: "hit", hit, point: { x: 1, y: 1 } });
  port.postMessage({ t: "element", id: 1, hit });
  port.postMessage({ t: "located", id: 1, items: [{ key: "k", bySelector: hit, byText: null }] });
  await wait();
  expect(f.events).toEqual([]);
  const answer = f.bridge.probe({ x: 3, y: 4 });
  await wait();
  const asked = got.at(-1);
  expect(asked).toMatchObject({ t: "probe", x: 3, y: 4 });
  port.postMessage({ t: "element", id: asked.id + 1, hit: null });
  port.postMessage({ t: "element", id: asked.id, hit });
  port.postMessage({ t: "element", id: asked.id, hit: null });
  expect(await answer).toEqual(hit);
});

test("step asks for the neighbouring element; a board that never answers gives undefined, and so does one that reloads", async () => {
  const f = frame();
  f.connect();
  f.load();
  const answer = f.bridge.step("#save", -1);
  await wait();
  expect(f.docs[0]!.got.at(-1)).toMatchObject({ t: "step", from: "#save", by: -1 });
  f.docs[0]!.port.postMessage({ t: "element", id: f.docs[0]!.got.at(-1).id, hit: null });
  expect(await answer).toBeNull();
  expect(await f.bridge.step(null, 1)).toBeUndefined();
  const cut = f.bridge.step(null, 1);
  f.load();
  expect(await cut).toBeUndefined();
});

test("locate resolves anchors on this side, only for keys that were asked, in lots of 200", async () => {
  const f = frame();
  f.connect();
  f.load();
  f.bridge.locate([{ key: "t1", anchor: anchor({ selector: "#save", text: "Save", relX: 0.5, relY: 0.5 }) }, { key: "t2", anchor: anchor({ selector: "#gone", text: "Gone" }) }]);
  await wait();
  const { port, got } = f.docs[0]!;
  const asked = got.at(-1);
  expect(asked.anchors).toEqual([{ key: "t1", selector: "#save", text: "Save" }, { key: "t2", selector: "#gone", text: "Gone" }]);
  port.postMessage({ t: "located", id: asked.id, items: [{ key: "t1", bySelector: hit, byText: null }, { key: "t2", bySelector: null, byText: null }, { key: "forged", bySelector: hit, byText: null }] });
  await wait();
  expect(f.events).toEqual([["located", [{ key: "t1", at: { x: 60, y: 40, found: "element" } }, { key: "t2", at: { x: 5, y: 6, found: "point" } }]]]);
  f.bridge.locate(Array.from({ length: 450 }, (_, i) => ({ key: `k${i}`, anchor: anchor({ text: "x" }) })));
  await wait();
  expect(got.slice(-3).map((m: any) => m.anchors.length)).toEqual([200, 200, 50]);
});

test("an attention item about comments opens its canvas project", () => {
  expect(uiHref({ view: "canvas", id: "cnv_abcdefghij" })).toBe("#/canvas/cnv_abcdefghij");
  expect(uiHref({ view: "canvas" })).toBe("#/canvas");
});

const item = (over: Record<string, unknown> = {}) => ({ selector: "#a", tag: "p", rect: { x: 0, y: 0, w: 1, h: 1 }, text: "", color: "", background: "", fontFamily: "", fontSize: 16, fontWeight: 400, lineHeight: 19,
  radius: [0, 0, 0, 0], padding: [0, 0, 0, 0], gap: null, overflowX: false, overflowY: false, clipped: false, role: null, name: null, focusable: false, href: null, ...over });
const chunk = (over: Record<string, unknown> = {}) => ({ t: "report", id: 1, seq: 0, last: true, truncated: false, elements: [item()], ...over });

test("a report is put together from its chunks, in order", async () => {
  const f = frame();
  f.connect();
  f.load();
  const answer = f.bridge.report();
  const { port, got } = f.docs[0]!;
  await wait();
  expect(got).toEqual([{ t: "report", id: 1 }]);
  port.postMessage(chunk({ id: 7, elements: [item({ tag: "forged" })] })); // an answer to no question
  port.postMessage(chunk({ last: false }));
  port.postMessage(chunk({ seq: 1, truncated: true, elements: [item({ tag: "b" })] }));
  expect(await answer).toEqual({ truncated: true, elements: [item(), item({ tag: "b" })] });
});

test("a report keeps the page colour its last chunk measured", async () => {
  const f = frame();
  f.connect();
  f.load();
  const answer = f.bridge.report();
  await wait();
  f.docs[0]!.port.postMessage(chunk({ pageBackground: "rgb(18, 18, 18)" }));
  expect(await answer).toEqual({ truncated: false, elements: [item()], pageBackground: "rgb(18, 18, 18)" });
});

for (const [why, messages] of Object.entries({
  "a chunk fails the schema": [chunk({ last: false }), chunk({ seq: 1, elements: [item({ extra: 1 })] })],
  "a chunk has over 200 elements": [chunk({ elements: Array.from({ length: 201 }, () => item()) })],
  "text is over its bound": [chunk({ elements: [item({ text: "x".repeat(201) })] })],
  "the page colour is over its bound": [chunk({ pageBackground: "x".repeat(201) })],
  "a chunk is missing": [chunk({ last: false }), chunk({ seq: 2 })],
  "there are over 5000 elements": Array.from({ length: 26 }, (_, seq) => chunk({ seq, last: seq === 25, elements: Array.from({ length: 200 }, () => item()) })),
})) test(`a report fails when ${why}`, async () => {
  const f = frame();
  f.connect();
  f.load();
  const answer = f.bridge.report();
  for (const m of messages) f.docs[0]!.port.postMessage(m);
  expect(await answer).toBeUndefined();
});

test("a report fails when the board leaves, the bridge closes or there is no board", async () => {
  const f = frame();
  f.connect();
  expect(await f.bridge.report()).toBeUndefined();
  f.load();
  const left = f.bridge.report();
  expect(await f.bridge.report()).toBeUndefined(); // one at a time
  f.load();
  expect(await left).toBeUndefined();
});

test("highlight asks the board to outline an element, and null clears it", async () => {
  const f = frame();
  f.connect();
  f.load();
  f.bridge.highlight("input.field-email");
  f.bridge.highlight(null);
  await wait();
  expect(f.docs[0]!.got).toEqual([{ t: "highlight", selector: "input.field-email" }, { t: "highlight", selector: null }]);
});

test("the bridge script keeps its highlight and the selector label out of the board's own elements", async () => {
  const { BRIDGE_SOURCE } = await import("../src/canvas/bridge");
  // The label is text on a child of the mark, and everything inside the mark is skipped when elements are listed.
  expect(BRIDGE_SOURCE).toContain("name.textContent = s");
  expect(BRIDGE_SOURCE).toContain("mark.appendChild(name)");
  expect(BRIDGE_SOURCE.match(/mark && mark\.contains\(el\)/g)).toHaveLength(2);
  expect(BRIDGE_SOURCE).not.toMatch(/name\.innerHTML|mark\.innerHTML/);
});
