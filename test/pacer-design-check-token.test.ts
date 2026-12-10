// token.color (static and computed), token.size and token.font.
import { expect, test } from "bun:test";
import { checkBoard } from "../plugins/pacer-design/checks";
import { el, only, PAGE, report, run, tokens } from "./fixtures/design/check-helpers";

test("token.color: a literal colour that is not a token value blocks; a token, var() and transparent do not", () => {
  const bad = run('<p style="color:#ff00aa;background:red;border:1px solid rgb(1,2,3)">x</p><style>.a{background:#123456}</style>', null);
  expect(only(bad, "token.color").map(f => f.severity)).toEqual(["block", "block", "block", "block"]);
  const good = run('<p style="color:#18181b;background:var(--surface, #fff);border:1px solid transparent;fill:currentColor">x</p><style>.a{color:rgb(24 24 27)}</style>', null);
  expect(only(good, "token.color")).toEqual([]);
});

test("token.color: the colours the browser painted are checked against both themes' token values", () => {
  const off = run(PAGE, report([el({ text: "hi", color: "rgb(255, 0, 170)", selector: "#a" }), el({ selector: "#b", background: "rgb(1, 2, 3) url()" })]));
  expect(only(off, "token.color")).toMatchObject([{ selector: "#a", severity: "block", theme: "light" }, { selector: "#b", severity: "block" }]);
  const ok = run(PAGE, report([el({ text: "hi", color: "rgb(24, 24, 27)", background: "rgb(245, 245, 247)" }), el({ background: "rgba(0, 0, 0, 0)" })]));
  expect(only(ok, "token.color")).toEqual([]);
});

test("token.size: font size, radius, padding and gap outside the scales block; values in them, zero and a pill radius do not", () => {
  const off = run(PAGE, report([el({ text: "x", fontSize: 13, radius: [5, 8, 8, 8], padding: [8, 9, 8, 8], gap: 10, selector: "#a" })]));
  const finding = only(off, "token.size");
  expect(finding).toHaveLength(1);
  expect(finding[0]).toMatchObject({ severity: "block", selector: "#a" });
  for (const part of ["font size 13px", "radius 5px", "padding 9px", "gap 10px"]) expect(finding[0]!.message).toContain(part);
  const ok = run(PAGE, report([el({ text: "x", fontSize: 14, radius: [8, 8, 8, 8], padding: [0, 16, 4, 16], gap: 12 }), el({ rect: { x: 0, y: 0, w: 40, h: 20 }, radius: [10, 10, 10, 10] })]));
  expect(only(ok, "token.size")).toEqual([]);
});

test("token.size: a size token is not part of the spacing scale (ruling P3-R25)", () => {
  // `size` tokens are outside the TokenSet, so a 28px control height cannot make 28px valid padding.
  expect(Object.keys(tokens)).not.toContain("size");
  const off = run(PAGE, report([el({ padding: [28, 0, 0, 0] })]));
  expect(only(off, "token.size")).toHaveLength(1);
});

test("token.font: a first family that the tokens do not name blocks", () => {
  const off = run(PAGE, report([el({ text: "x", fontFamily: '"Comic Sans MS", cursive', selector: "#a" })]));
  expect(only(off, "token.font")).toMatchObject([{ severity: "block", selector: "#a" }]);
  expect(only(run(PAGE, report([el({ text: "x" }), el({ fontFamily: "Comic Sans MS" })])), "token.font")).toEqual([]);
});

test("a board with no design system gets none of the token rules", () => {
  const findings = checkBoard('<p style="color:#ff00aa">x</p>', null, report([el({ text: "x", color: "rgb(255, 0, 170)", fontSize: 13 })]));
  expect(findings.filter(f => f.rule.startsWith("token.") || f.rule === "component.duplicate" || f.rule === "system.stale")).toEqual([]);
});

test("a colour the checks cannot evaluate is said, never skipped; the colour spaces they can evaluate are", () => {
  const unk = (css: string) => only(run(`<p style="${css}">x</p>`, null), "color.unverified");
  expect(unk("color:color-mix(in srgb, red, blue)")).toMatchObject([{ severity: "warn" }]);
  expect(unk("color:color-mix(in srgb, red, blue)")[0]!.message).toContain("token.color and a11y.contrast were not checked");
  expect(unk("color:color(rec2020 1 0 0)")).toHaveLength(1);
  // These are evaluated: not a token, so token.color blocks, and no "unverified".
  for (const css of ["color:oklch(0.9 0.01 100)", "color:oklab(60% 0.1 0.1)", "color:lab(50 40 30)", "color:lch(50 40 30)", "color:hwb(120 10% 10%)", "color:hsl(200 50% 50%)", "color:color(srgb 1 0 0)", "color:color(display-p3 0.5 0.2 0.1)", "background:rebeccapurple"]) {
    expect(unk(css)).toEqual([]);
    expect(only(run(`<p style="${css}">x</p>`, null), "token.color")).toHaveLength(1);
  }
  // Computed values the browser kept as written:
  const rep = report([el({ selector: "#a", text: "x", color: "color-mix(in srgb, red, blue)" }), el({ selector: "#b", text: "x", color: "oklch(0.2 0.01 100)", background: "oklch(0.95 0.01 100)" })]);
  const found = run(PAGE, rep);
  expect(only(found, "color.unverified")).toMatchObject([{ selector: "#a", severity: "warn" }]);
  expect(only(found, "token.color").map(f => f.selector)).toEqual(["#b", "#b"]);
  expect(only(found, "a11y.contrast")).toEqual([]);
  // oklch text on an oklch background is judged by the colours it really is.
  const low = run(PAGE, report([el({ selector: "#c", text: "x", color: "oklch(0.9 0.01 100)", background: "oklch(0.95 0.01 100)" })]));
  expect(only(low, "a11y.contrast")).toHaveLength(1);
  expect(only(run(PAGE, report([el({ selector: "#c", text: "x", color: "oklch(0.2 0.01 100)", background: "oklch(0.98 0.01 100)" })])), "a11y.contrast")).toEqual([]);
});

test("C5: a painted colour the checks cannot evaluate is said on a board with no design system too, since contrast skips it", () => {
  const found = checkBoard("<p>x</p>", null, report([el({ selector: "#a", text: "x", color: "color-mix(in srgb, red, blue)" }), el({ selector: "#b", background: "color-mix(in srgb, red, blue)" })]));
  expect(only(found, "color.unverified").map(f => f.selector)).toEqual(["#a", "#b"]);
  // M5: token.color does not apply without a system, so the message names only contrast.
  expect(only(found, "color.unverified")[0]!.message).toContain("so a11y.contrast was not checked");
  expect(only(found, "color.unverified")[0]!.message).not.toContain("token.color");
  expect(only(found, "a11y.contrast")).toEqual([]);
});

test("token.color: a painted colour with spaces in it is named whole in the message", () => {
  const off = run(PAGE, report([el({ selector: "#c", background: "rgb(59, 130, 246) none repeat scroll 0% 0%" }), el({ selector: "#d", text: "hi", color: "rgb(59, 130, 246)" })]));
  const messages = only(off, "token.color").map(f => f.message);
  expect(messages).toContain("background rgb(59, 130, 246) is not a colour token");
  expect(messages.some(m => m.startsWith("text colour rgb(59, 130, 246) is not a colour token"))).toBe(true);
});
