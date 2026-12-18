import { expect, test } from "bun:test";
import { ASSISTANT_SIZE_KEYS, assistantSizeShortcut, createKeyRegistry, shiftModLabel } from "../app/src/keys/registry";

type Target = { tagName?: string; isContentEditable?: boolean; type?: string };
let now = 0;
const key = (k: string, mods: { ctrlKey?: boolean; metaKey?: boolean; altKey?: boolean } = {}, target: Target = { tagName: "BODY" }) => {
  const event = { key: k, ctrlKey: false, metaKey: false, altKey: false, ...mods, target, prevented: false, preventDefault() { event.prevented = true; } };
  return event;
};
function setup(control = false) {
  const ran: string[] = [];
  let inControl = control;
  const registry = createKeyRegistry({ controlActive: () => inControl, timeoutMs: 1000, now: () => now });
  const add = (keys: string, scope = "global", allowInControl = false) => registry.register({ keys, label: keys, scope, run: () => ran.push(keys), allowInControl });
  return { registry, ran, add, setControl: (v: boolean) => { inControl = v; } };
}

test("g then o runs a sequence shortcut and prevents the default", () => {
  now = 0;
  const { registry, ran, add } = setup();
  add("g o");
  expect(registry.handle(key("g"))).toBe(false);
  const o = key("o");
  expect(registry.handle(o)).toBe(true);
  expect(o.prevented).toBe(true);
  expect(ran).toEqual(["g o"]);
});

test("a pause longer than the timeout drops the sequence", () => {
  now = 0;
  const { registry, ran, add } = setup();
  add("g o");
  registry.handle(key("g"));
  now = 1500;
  registry.handle(key("o"));
  expect(ran).toEqual([]);
});

test("single keys do nothing while focus is in a text field, select or contenteditable", () => {
  const { registry, ran, add } = setup();
  add("a", "global");
  for (const target of [{ tagName: "INPUT", type: "text" }, { tagName: "TEXTAREA" }, { tagName: "SELECT" }, { tagName: "DIV", isContentEditable: true }]) {
    expect(registry.handle(key("a", {}, target))).toBe(false);
  }
  expect(ran).toEqual([]);
  registry.handle(key("a", {}, { tagName: "BUTTON" }));
  expect(ran).toEqual(["a"]);
});

test("Escape still works from inside an input", () => {
  const { registry, ran, add } = setup();
  add("Escape");
  expect(registry.handle(key("Escape", {}, { tagName: "INPUT" }))).toBe(true);
  expect(ran).toEqual(["Escape"]);
});

test("only Ctrl-] works while a terminal is in control", () => {
  const { registry, ran, add, setControl } = setup(true);
  add("a"); add("Escape"); add("Ctrl-]", "global", true);
  registry.handle(key("a"));
  registry.handle(key("Escape"));
  registry.handle(key("]", { ctrlKey: true }));
  expect(ran).toEqual(["Ctrl-]"]);
  setControl(false);
  registry.handle(key("a"));
  expect(ran).toEqual(["Ctrl-]", "a"]);
});

test("scoped shortcuts run only in their scope", () => {
  const { registry, ran, add } = setup();
  add("a", "review");
  registry.setScope("dispatch");
  registry.handle(key("a"));
  expect(ran).toEqual([]);
  registry.setScope("review");
  registry.handle(key("a"));
  expect(ran).toEqual(["a"]);
});

test("Cmd and Alt combinations are left to the browser", () => {
  const { registry, ran, add } = setup();
  add("d");
  expect(registry.handle(key("d", { metaKey: true }))).toBe(false);
  expect(registry.handle(key("d", { altKey: true }))).toBe(false);
  expect(registry.handle(key("d", { ctrlKey: true }))).toBe(false);
  expect(ran).toEqual([]);
});

test("question mark and shifted keys match by their character", () => {
  const { registry, ran, add } = setup();
  add("?");
  registry.handle(key("?"));
  expect(ran).toEqual(["?"]);
});

test("unregister removes a shortcut from the list", () => {
  const { registry, add } = setup();
  const off = add("g r");
  add("?");
  expect(registry.list().map(s => s.keys)).toEqual(["g r", "?"]);
  off();
  expect(registry.list().map(s => s.keys)).toEqual(["?"]);
});

test("a key a dialog already handled does not also run a global shortcut", () => {
  const { registry, ran, add } = setup();
  add("Escape");
  const e = { ...key("Escape"), defaultPrevented: true };
  expect(registry.handle(e)).toBe(false);
  expect(ran).toEqual([]);
});

test("while a dialog is open no shortcut runs or swallows the key, so the dialog's own Escape works", () => {
  let dialog = true;
  const ran: string[] = [];
  const registry = createKeyRegistry({ controlActive: () => false, blocked: () => dialog });
  for (const keys of ["a", "Escape", "?"]) registry.register({ keys, label: keys, scope: "global", run: () => ran.push(keys) });
  for (const k of ["a", "Escape", "?"]) { const e = key(k); expect(registry.handle(e)).toBe(false); expect(e.prevented).toBe(false); }
  expect(ran).toEqual([]);
  dialog = false;
  registry.handle(key("a"));
  expect(ran).toEqual(["a"]);
});

test("dialogOpen finds an open modal dialog", async () => {
  const { dialogOpen } = await import("../app/src/keys/instance");
  expect(dialogOpen({ querySelector: (s: string) => (s === "dialog[open]" ? {} : null) })).toBe(true);
  expect(dialogOpen({ querySelector: () => null })).toBe(false);
  expect(dialogOpen(undefined)).toBe(false);
});

test('the shell detects terminal control ownership from the session marker', async () => {
 const { sessionControlActive } = await import('../app/src/keys/instance');
 expect(sessionControlActive({querySelector:s=>s==='[data-session-control="true"]'?{}:null})).toBe(true);
 expect(sessionControlActive({querySelector:()=>null})).toBe(false);
 expect(sessionControlActive(undefined)).toBe(false);
});

test("Meta-[ and Meta-] stay with the browser in a text field; Mod-k still runs", () => {
  const { registry, ran, add } = setup();
  add("Meta-["); add("Meta-]"); add("Mod-k");
  for (const k of ["[", "]"]) {
    const e = key(k, { metaKey: true }, { tagName: "TEXTAREA" });
    expect(registry.handle(e)).toBe(false);
    expect(e.prevented).toBe(false);
  }
  expect(ran).toEqual([]);
  registry.handle(key("k", { metaKey: true }, { tagName: "TEXTAREA" }));
  expect(ran).toEqual(["Mod-k"]);
});

test("right panel uses Alt plus the platform command modifier without stealing terminal keys", () => {
  for (const mac of [true, false]) {
    let runs = 0, control = false;
    const registry = createKeyRegistry({ mac, controlActive: () => control });
    registry.register({ keys: "Alt-Mod-b", label: "Right panel", scope: "global", run: () => runs++ });
    const mods = { altKey: true, metaKey: mac, ctrlKey: !mac };
    expect(registry.handle(key("b", mods, { tagName: "INPUT", type: "text" }))).toBe(true);
    expect(runs).toBe(1);
    expect(registry.handle(key("b", { ctrlKey: true }))).toBe(false);
    expect(registry.handle(key("b", { altKey: true }))).toBe(false);
    control = true;
    expect(registry.handle(key("b", mods))).toBe(false);
    expect(runs).toBe(1);
  }
});

test("a surface that claims the keyboard keeps plain keys and page shortcuts, and lets app-wide modifier shortcuts through", () => {
  now = 0;
  const { registry, ran, add } = setup();
  registry.setScope("sessions");
  add("s", "sessions"); add("g t"); add("Escape"); add("Ctrl-j"); add("Mod-k"); add("Ctrl-x", "sessions");
  const sheet = { tagName: "SECTION" }, page = { tagName: "BODY" };
  const release = registry.claim(target => target === sheet);
  for (const k of ["s", "g", "t", "Escape"]) expect(registry.handle(key(k, {}, sheet))).toBe(false);
  registry.handle(key("x", { ctrlKey: true }, sheet));
  expect(ran).toEqual([]);
  // A sequence begun on the page does not finish with a key typed in the sheet, nor the other way round.
  registry.handle(key("g", {}, page)); registry.handle(key("t", {}, sheet)); registry.handle(key("t", {}, page));
  expect(ran).toEqual([]);
  registry.handle(key("j", { ctrlKey: true }, sheet)); registry.handle(key("k", { metaKey: true }, sheet)); registry.handle(key("s", {}, page));
  expect(ran).toEqual(["Ctrl-j", "Mod-k", "s"]);
  release();
  registry.handle(key("s", {}, sheet));
  expect(ran).toEqual(["Ctrl-j", "Mod-k", "s", "s"]);
});

test("Shift-Mod-e expands the assistant on either platform, in a text field, and clashes with no other binding", () => {
  for (const mac of [true, false]) {
    const ran: string[] = [];
    const registry = createKeyRegistry({ controlActive: () => false, mac });
    registry.register(assistantSizeShortcut(() => ran.push("size")));
    registry.register({ keys: "Mod-k", label: "k", scope: "global", run: () => ran.push("k") });
    const mod = mac ? { metaKey: true } : { ctrlKey: true };
    // Browsers disagree on the case of `key` with Shift held; the physical key decides.
    for (const k of ["E", "e"]) {
      const event = Object.assign(key(k, mod, { tagName: "INPUT", type: "text" }), { shiftKey: true, code: "KeyE" });
      expect(registry.handle(event)).toBe(true);
      expect(event.prevented).toBe(true);
    }
    // The other modifier, or no Shift, is not it.
    expect(registry.handle({ ...key("E", mac ? { ctrlKey: true } : { metaKey: true }), shiftKey: true, code: "KeyE" })).toBe(false);
    expect(registry.handle({ ...key("e", mod), code: "KeyE" })).toBe(false);
    // An unregistered Shift-Mod key falls through as before.
    expect(registry.handle({ ...key("K", mod), shiftKey: true, code: "KeyK" })).toBe(false);
    expect(ran).toEqual(["size", "size"]);
    // A surface that claims the keyboard still lets it through: it is an app-wide modifier shortcut.
    registry.claim(() => true);
    expect(registry.handle({ ...key("E", mod), shiftKey: true, code: "KeyE" })).toBe(true);
  }
  expect(ASSISTANT_SIZE_KEYS).toBe("Shift-Mod-e");
  expect(shiftModLabel(ASSISTANT_SIZE_KEYS, true)).toBe("⇧⌘E");
  expect(shiftModLabel(ASSISTANT_SIZE_KEYS, false)).toBe("Ctrl+Shift+E");
});
