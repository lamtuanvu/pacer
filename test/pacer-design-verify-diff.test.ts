// The built-versus-board comparison: pure, with the tolerances of the plan (lengths 1px, colours as 8-bit sRGB, weight exact, first family).
import { expect, test } from "bun:test";
import { acceptFile } from "../plugins/pacer-design/handoff/accept";
import { selectPoints } from "../plugins/pacer-design/handoff/select";
import { capMismatches, diffPoints, extraElementNames } from "../plugins/pacer-design/verify/diff";
import { matchPoints } from "../plugins/pacer-design/verify/match";
import { el, report, tokens } from "./fixtures/design/check-helpers";

const board = [
  el({ selector: "#title", tag: "h1", text: "Welcome back", fontSize: 24, fontWeight: 600, lineHeight: 32, color: "rgb(17, 24, 39)" }),
  el({ selector: "#count", tag: "span", text: "12 items" }),
  el({ selector: "#go", tag: "button", text: "Go", focusable: true, role: "button", background: "rgb(29, 78, 216)", radius: [8, 8, 8, 8], padding: [8, 16, 8, 16], rect: { x: 0, y: 0, w: 120, h: 40 } }),
];
const accept = acceptFile({ board: "home", hash: "h", viewport: { w: 1440, h: 900 }, theme: "light", points: selectPoints(report(board), tokens) });
const built = (over: Record<string, object> = {}, extra: ReturnType<typeof el>[] = []) => report([...board.map(e => el({ ...e, ...(over[e.selector] ?? {}) })), ...extra]);
const keyOf = (selector: string) => accept.points.find(p => p.selector === selector)!.key;

test("identical reports give no mismatches", () => {
  const r = diffPoints(accept, built());
  expect(r).toMatchObject({ board: "home", hash: "h", matched: 3, mismatches: [], extraElements: 0 });
});

test("a 1px size difference passes and 2px fails, naming the property", () => {
  expect(diffPoints(accept, built({ "#go": { rect: { x: 0, y: 0, w: 121, h: 39 } } })).mismatches).toEqual([]);
  const r = diffPoints(accept, built({ "#go": { rect: { x: 0, y: 0, w: 122, h: 40 } } }));
  expect(r.mismatches).toMatchObject([{ key: keyOf("#go"), selector: "#go", kind: "style", property: "width", expected: "120", actual: "122" }]);
  expect(diffPoints(accept, built({ "#go": { padding: [8, 18, 8, 16] } })).mismatches[0]).toMatchObject({ kind: "style", property: "padding" });
});

test("colours compare as 8-bit sRGB whatever their notation", () => {
  expect(diffPoints(accept, built({ "#title": { color: "#111827" } })).mismatches).toEqual([]);
  expect(diffPoints(accept, built({ "#title": { color: "rgb(17, 24, 40)" } })).mismatches[0]).toMatchObject({ property: "color", expected: "#111827", actual: "#111828" });
});

test("font weight is exact and the font family is compared on its first name, ignoring case", () => {
  expect(diffPoints(accept, built({ "#title": { fontWeight: 650 } })).mismatches[0]).toMatchObject({ property: "fontWeight", expected: "600", actual: "650" });
  expect(diffPoints(accept, built({ "#title": { fontWeight: 600 } })).mismatches).toEqual([]);
  expect(diffPoints(accept, built({ "#title": { fontFamily: "SYSTEM-UI, Arial" } })).mismatches).toEqual([]);
  expect(diffPoints(accept, built({ "#title": { fontFamily: "Arial, system-ui" } })).mismatches[0]).toMatchObject({ property: "fontFamily" });
});

test("an element that matches no selector is found by its text within the same tag, else reported missing", () => {
  const moved = report([el({ selector: "main > h1.page", tag: "h1", text: "Welcome back", fontSize: 24, fontWeight: 600, lineHeight: 32, color: "rgb(17, 24, 39)" }), board[1]!, board[2]!]);
  const found = matchPoints(accept, moved);
  expect(found.get(keyOf("#title"))?.selector).toBe("main > h1.page");
  expect(diffPoints(accept, moved).mismatches).toEqual([]);
  // The same text under another tag does not count; a dynamic point has no text to fall back on.
  const gone = report([el({ selector: "p.x", tag: "p", text: "Welcome back" }), board[2]!]);
  const r = diffPoints(accept, gone);
  expect(r.mismatches).toMatchObject([{ key: keyOf("#title"), selector: "#title", kind: "missing" }, { key: keyOf("#count"), selector: "#count", kind: "missing" }]);
  expect(r.matched).toBe(1);
});

test("a much larger built screen: extra elements are counted, never compared", () => {
  const extra = Array.from({ length: 400 }, (_, i) => el({ selector: `#row${i}`, tag: "li", text: `row ${i}`, color: "rgb(1, 2, 3)" }));
  const r = diffPoints(accept, built({}, extra));
  expect(r.extraElements).toBe(400);
  expect(r.mismatches).toEqual([]);
});

test("a dynamic text point ignores different text; a literal one reports it", () => {
  const r = diffPoints(accept, built({ "#count": { text: "99 items" }, "#title": { text: "Hello" } }));
  expect(r.mismatches).toMatchObject([{ key: keyOf("#title"), selector: "#title", kind: "text", expected: "Welcome back", actual: "Hello" }]);
});

test("results are sorted by key and the comparison is deterministic", () => {
  const r = diffPoints(accept, built({ "#go": { fontSize: 20 }, "#title": { fontSize: 30 }, "#count": { fontSize: 30 } }));
  const keys = r.mismatches.map(m => m.key);
  expect(keys).toEqual([...keys].sort());
  expect(JSON.stringify(diffPoints(accept, built({ "#go": { fontSize: 20 } })))).toBe(JSON.stringify(diffPoints(accept, built({ "#go": { fontSize: 20 } }))));
  expect(diffPoints(accept, built(), { url: "http://127.0.0.1:1/", at: 5 })).toMatchObject({ url: "http://127.0.0.1:1/", at: 5 });
});

test("a screen built exactly passes whatever the colour's alpha: translucent and every transparent spelling are one value", () => {
  const board = [
    el({ selector: "#a", tag: "p", text: "Soft", color: "rgba(17, 24, 39, 0.6)", background: "rgba(37, 99, 235, 0.1)" }),
    el({ selector: "#b", tag: "p", text: "Clear", color: "rgb(1, 2, 3)", background: "rgba(255, 255, 255, 0)" }),
  ];
  const a = acceptFile({ board: "x", hash: "h", viewport: { w: 1440, h: 900 }, theme: "light", points: selectPoints(report(board), tokens) });
  expect(diffPoints(a, report(board)).mismatches).toEqual([]);
  // The same colour as an 8-bit hex, and a transparent one written another way, are equal; another alpha is not.
  const other = report([el({ ...board[0]!, color: "#11182799", background: "rgba(37, 99, 235, 0.1)" }), el({ ...board[1]!, background: "transparent" })]);
  expect(diffPoints(a, other).mismatches).toEqual([]);
  expect(diffPoints(a, report([el({ ...board[0]!, color: "rgba(17, 24, 39, 0.9)" }), board[1]!])).mismatches).toMatchObject([{ property: "color" }]);
});

test("colours in other spaces equal their sRGB hex, and quoted family names are compared by name", () => {
  const a = acceptFile({ board: "x", hash: "h", viewport: { w: 1, h: 1 }, theme: "light", points: selectPoints(report([el({ selector: "#a", text: "t", color: "#ff0000", fontFamily: '"Inter", sans-serif' })]), tokens) });
  expect(diffPoints(a, report([el({ selector: "#a", text: "t", color: "color(srgb 1 0 0)", fontFamily: "inter, serif" })])).mismatches).toEqual([]);
});

test("a literal text of any is text, not the dynamic marker", () => {
  const points = selectPoints(report([el({ selector: "#a", tag: "button", text: "any", focusable: true }), el({ selector: "#b", tag: "p", text: "3 new" })]), tokens);
  expect(points.map(p => [p.text, p.dynamic === true])).toEqual([["any", false], ["any", true]]);
  const a = acceptFile({ board: "x", hash: "h", viewport: { w: 1, h: 1 }, theme: "light", points });
  const built = report([el({ selector: "#a", tag: "button", text: "other", focusable: true }), el({ selector: "#b", tag: "p", text: "9 new" })]);
  expect(diffPoints(a, built).mismatches).toMatchObject([{ kind: "text", expected: "any", actual: "other" }]);
});

test("each difference carries where the element is on the board and on the built screen, for the canvas to outline it", () => {
  const r = diffPoints(accept, built({ "#go": { rect: { x: 10, y: 20, w: 122, h: 40 } } }));
  expect(r.mismatches[0]!.rects).toEqual({ board: { x: 0, y: 0, w: 120, h: 40 }, built: { x: 10, y: 20, w: 122, h: 40 } });
  // A point written by an older handoff has no board position; a missing element has no built one.
  const old = { ...accept, points: accept.points.map(({ rect: _rect, ...p }) => p) };
  expect(diffPoints(old, built({ "#go": { rect: { x: 10, y: 20, w: 122, h: 40 } } })).mismatches[0]!.rects).toEqual({ built: { x: 10, y: 20, w: 122, h: 40 } });
});

test("a long list of differences is cut to the host's limit, keeping every missing element, and says how many were left out", () => {
  const style = (i: number) => ({ key: `p${i % 70}`, selector: `#e${i}`, kind: "style" as const, property: "color", expected: "a", actual: "b" });
  const missing = (i: number) => ({ key: `m${i}`, selector: `#m${i}`, kind: "missing" as const });
  const list = [...Array.from({ length: 700 }, (_, i) => style(i)), ...Array.from({ length: 10 }, (_, i) => missing(i))];
  const cut = capMismatches(list, 500);
  expect(cut.mismatches.length).toBe(500);
  expect(cut.omitted).toBe(210);
  expect(cut.mismatches.filter(m => m.kind === "missing").length).toBe(10);
  // The kept ones stay in their order.
  expect(cut.mismatches[0]).toEqual(style(0));
  expect(capMismatches(list.slice(0, 20), 500)).toEqual({ mismatches: list.slice(0, 20), omitted: 0 });
});

// The canvas end-to-end case (v0.26.0): the built page gave the password hint an id, so its selector changed, and the hint's text has a
// digit ("At least 8 characters."), so its point is dynamic and has no text to fall back on. It was reported missing though it is there.
const FORM = "html > body > main > section > form";
const e2eBoard = [
  el({ selector: `${FORM} > label:nth-of-type(1)`, tag: "label", text: "Email", rect: { x: 577, y: 380, w: 286, h: 64 } }),
  el({ selector: `${FORM} > label:nth-of-type(1) > input`, tag: "input", text: "", role: "textbox", focusable: true, rect: { x: 577, y: 402, w: 286, h: 40 } }),
  el({ selector: `${FORM} > label:nth-of-type(2)`, tag: "label", text: "Password At least 8 characters.", rect: { x: 577, y: 456, w: 286, h: 84 } }),
  el({ selector: `${FORM} > label:nth-of-type(2) > input`, tag: "input", text: "", role: "textbox", focusable: true, rect: { x: 577, y: 478, w: 286, h: 40 } }),
  el({ selector: `${FORM} > label:nth-of-type(2) > span`, tag: "span", text: "At least 8 characters.", rect: { x: 577, y: 522.75, w: 286, h: 20 } }),
  el({ selector: `${FORM} > button`, tag: "button", text: "Create account", role: "button", focusable: true, rect: { x: 577, y: 560, w: 286, h: 44 } }),
];
const e2eAccept = acceptFile({ board: "signup-card", hash: "h", viewport: { w: 1440, h: 800 }, theme: "light", points: selectPoints(report(e2eBoard), tokens) });
const e2eKey = (selector: string) => e2eAccept.points.find(p => p.selector === selector)!.key;

test("e2e: an element present with other markup (an id, so another selector) is matched by tag and place, not reported missing", () => {
  const hint = e2eBoard[4]!;
  const built = report([...e2eBoard.slice(0, 4), el({ ...hint, selector: "#password-hint", rect: { ...hint.rect, y: 523 } }), e2eBoard[5]!]);
  const r = diffPoints(e2eAccept, built);
  expect(r.mismatches.filter(m => m.kind === "missing")).toEqual([]);
  expect(r.matched).toBe(e2eAccept.points.length);
  expect(matchPoints(e2eAccept, built).get(e2eKey(hint.selector))?.selector).toBe("#password-hint");
  // Far from where the board has it, another span is not the hint.
  const elsewhere = report([...e2eBoard.slice(0, 4), el({ ...hint, selector: "#password-hint", rect: { ...hint.rect, y: 700 } }), e2eBoard[5]!]);
  expect(diffPoints(e2eAccept, elsewhere).mismatches).toMatchObject([{ key: e2eKey(hint.selector), kind: "missing" }]);
  // Two same-tag candidates at that place (rows of a list) are ambiguous: the point is still missing, never matched to a neighbour.
  const twins = report([...e2eBoard.slice(0, 4), el({ ...hint, selector: "#a" }), el({ ...hint, selector: "#b", rect: { ...hint.rect, y: hint.rect.y + 10 } }), e2eBoard[5]!]);
  expect(diffPoints(e2eAccept, twins).mismatches.filter(m => m.kind === "missing").map(m => m.key)).toEqual([e2eKey(hint.selector)]);
  // Nor is an element of another size there.
  const wide = report([...e2eBoard.slice(0, 4), el({ ...hint, selector: "#password-hint", rect: { ...hint.rect, w: 600 } }), e2eBoard[5]!]);
  expect(diffPoints(e2eAccept, wide).mismatches.filter(m => m.kind === "missing").map(m => m.key)).toEqual([e2eKey(hint.selector)]);
});

test("a control rebuilt with another tag but the same role and text is found by its role", () => {
  const button = e2eBoard[5]!;
  const built = report([...e2eBoard.slice(0, 5), el({ ...button, selector: "#go", tag: "a", rect: { ...button.rect, y: 900 } })]);
  expect(matchPoints(e2eAccept, built).get(e2eKey(button.selector))?.selector).toBe("#go");
});

test("every point has a readable label: role or tag and its text (or accessible name), else the labelled element it sits in", () => {
  const label = (selector: string) => e2eAccept.points.find(p => p.selector === selector)!.label;
  expect(label(`${FORM} > button`)).toBe('button "Create account"');
  expect(label(`${FORM} > label:nth-of-type(1)`)).toBe('label "Email"');
  expect(label(`${FORM} > label:nth-of-type(2) > span`)).toBe('span "At least 8 characters."');
  expect(label(`${FORM} > label:nth-of-type(1) > input`)).toBe('textbox in label "Email"');
  const named = selectPoints(report([el({ selector: "#q", tag: "input", role: "searchbox", name: "Search tasks", focusable: true })]), tokens)[0]!;
  expect(named.label).toBe('searchbox "Search tasks"');
  // Long text is cut, and the role is kept on the point for matching.
  const long = selectPoints(report([el({ selector: "#p", tag: "p", text: "x".repeat(200) })]), tokens)[0]!;
  expect(long.label!.length).toBeLessThanOrEqual(60);
  expect(e2eAccept.points.find(p => p.tag === "button")!.role).toBe("button");
});

test("the built screen's extra elements are named, not only counted: role or tag, name or text, selector", () => {
  const extra = [
    el({ selector: "#help", tag: "a", text: "Need   help?", role: "link", name: "Need help?" }),
    el({ selector: "footer > p", tag: "p", text: "© 2026" }),
    el({ selector: "#spacer", tag: "div", text: "" }),
  ];
  const r = diffPoints(accept, built({}, extra));
  expect(r.extraElements).toBe(3);
  const named = extraElementNames(accept, built({}, extra));
  expect(named).toEqual({ names: ['link "Need help?" (#help)', 'p "© 2026" (footer > p)', "div (#spacer)"], more: 0 });
  expect(extraElementNames(accept, built()).names).toEqual([]);
  // A long list names the first ones and says how many more.
  const many = Array.from({ length: 25 }, (_, i) => el({ selector: `#x${i}`, tag: "span", text: `x${i}` }));
  expect(extraElementNames(accept, built({}, many), 20)).toMatchObject({ more: 5 });
  expect(extraElementNames(accept, built({}, many), 20).names).toHaveLength(20);
});
