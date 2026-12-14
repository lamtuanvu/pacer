// a11y.contrast, a11y.name and layout.overflow.
import { expect, test } from "bun:test";
import { checkBoard, readReport } from "../plugins/pacer-design/checks";
import { el, only, PAGE, report, run, tokens } from "./fixtures/design/check-helpers";

const box = (x: number, y: number, w: number, h: number) => ({ x, y, w, h });

test("a11y.contrast: text below 4.5:1 blocks, at or above it passes", () => {
  const low = run(PAGE, report([el({ text: "x", color: "rgb(150, 150, 150)", background: "rgb(255, 255, 255)", selector: "#a" })]));
  expect(only(low, "a11y.contrast")).toMatchObject([{ severity: "block", selector: "#a" }]);
  expect(only(low, "a11y.contrast")[0]!.message).toContain("below 4.5:1");
  expect(only(run(PAGE, report([el({ text: "x", color: "rgb(24, 24, 27)", background: "rgb(255, 255, 255)" })])), "a11y.contrast")).toEqual([]);
});

test("a11y.contrast: large text needs 3:1 (24 px, or 18.66 px bold)", () => {
  const grey = { color: "rgb(130, 130, 130)", background: "rgb(255, 255, 255)", text: "x" };
  expect(only(run(PAGE, report([el({ ...grey, fontSize: 14 })])), "a11y.contrast")).toHaveLength(1);
  expect(only(run(PAGE, report([el({ ...grey, fontSize: 24 })])), "a11y.contrast")).toEqual([]);
  expect(only(run(PAGE, report([el({ ...grey, fontSize: 19, fontWeight: 700 })])), "a11y.contrast")).toEqual([]);
  expect(only(run(PAGE, report([el({ ...grey, fontSize: 19, fontWeight: 400 })])), "a11y.contrast")).toHaveLength(1);
  expect(only(run(PAGE, report([el({ color: "rgb(200, 200, 200)", background: "rgb(255, 255, 255)", text: "x", fontSize: 30 })])), "a11y.contrast")).toHaveLength(1);
});

test("a11y.contrast is measured against the nearest opaque ancestor background, not the page", () => {
  // Light grey text on a transparent child of a dark card: fine against the card, failing against the white canvas.
  const dark = el({ selector: "#card", tag: "div", rect: box(0, 0, 400, 200), background: "rgb(20, 20, 30)" });
  const child = el({ selector: "html > body > div > p", rect: box(10, 10, 100, 20), text: "x", color: "rgb(200, 200, 210)" });
  expect(only(run(PAGE, report([dark, child])), "a11y.contrast")).toEqual([]);
  expect(only(run(PAGE, report([child])), "a11y.contrast")).toHaveLength(1);
  // A translucent layer between: composited over the opaque one below it.
  const glass = el({ selector: "#glass", tag: "div", rect: box(5, 5, 300, 100), background: "rgba(255, 255, 255, 0.9)" });
  expect(only(run(PAGE, report([dark, glass, child])), "a11y.contrast")).toHaveLength(1);
  // The ancestor is found by selector path too, when the boxes do not nest.
  const parent = el({ selector: "html > body > div", tag: "div", rect: box(0, 0, 10, 10), background: "rgb(20, 20, 30)" });
  const far = el({ selector: "html > body > div > p", rect: box(500, 500, 100, 20), text: "x", color: "rgb(200, 200, 210)" });
  expect(only(run(PAGE, report([parent, far])), "a11y.contrast")).toEqual([]);
  // A background image cannot be measured: not judged.
  const photo = el({ selector: "#photo", tag: "div", rect: box(0, 0, 400, 200), background: "rgba(0, 0, 0, 0) linear-gradient(red, blue)" });
  expect(only(run(PAGE, report([photo, el({ ...child, selector: "#photo > p" })])), "a11y.contrast")).toEqual([]);
});

test("a11y.name: a focusable element or an image without a name blocks", () => {
  const off = run(PAGE, report([
    el({ selector: "#b", tag: "button", role: "button", focusable: true, name: null }),
    el({ selector: "#i", tag: "img", role: "img", name: "  " }),
    el({ selector: "#ok1", tag: "button", role: "button", focusable: true, name: "Save" }),
    el({ selector: "#ok2", tag: "img", role: "presentation", name: null }),
    el({ selector: "#ok3", tag: "p" }),
  ]));
  expect(only(off, "a11y.name")).toMatchObject([{ selector: "#b", severity: "block" }, { selector: "#i", severity: "block" }]);
});

test("layout.overflow: warns for text that overflows or is clipped, not for an empty box", () => {
  const found = run(PAGE, report([
    el({ selector: "#a", text: "long text", overflowX: true }),
    el({ selector: "#b", text: "cut", clipped: true }),
    el({ selector: "#c", text: "", overflowX: true }),
    el({ selector: "#d", text: "fits" }),
    el({ selector: "#e", text: "tall", overflowY: true }),
  ]));
  expect(only(found, "layout.overflow")).toMatchObject([{ selector: "#a", severity: "warn" }, { selector: "#b", severity: "warn" }]);
});

test("a board with no design system still gets the rules that need none", () => {
  const found = checkBoard(PAGE, null, report([el({ selector: "#b", tag: "button", focusable: true, text: "x", color: "rgb(200,200,200)", background: "rgb(255,255,255)", overflowX: true })]));
  expect(found.map(f => f.rule)).toEqual(["a11y.contrast", "a11y.name", "layout.overflow"]);
});

test("a11y.contrast: exact boundaries (4.5 and 3.0, 18.66 px bold)", () => {
  // #767676 on white is 4.54:1 (passes); #777777 is 4.48:1 (fails).
  const on = (color: string, extra: object = {}) => only(run(PAGE, report([el({ text: "x", color, background: "rgb(255, 255, 255)", ...extra })])), "a11y.contrast");
  expect(on("rgb(118, 118, 118)")).toEqual([]);
  expect(on("rgb(119, 119, 119)")).toHaveLength(1);
  // #949494 is 3.03:1 (passes as large text); #959595 is 2.99:1 (fails).
  expect(on("rgb(148, 148, 148)", { fontSize: 24 })).toEqual([]);
  expect(on("rgb(150, 150, 150)", { fontSize: 24 })).toHaveLength(1);
  expect(on("rgb(148, 148, 148)", { fontSize: 18.66, fontWeight: 700 })).toEqual([]);
  expect(on("rgb(148, 148, 148)", { fontSize: 18.65, fontWeight: 700 })).toHaveLength(1);
  expect(on("rgb(148, 148, 148)", { fontSize: 23.99 })).toHaveLength(1);
});

test("a11y.contrast: the page behind a transparent body is the report's root background, then the theme's token, then white", () => {
  const text = (over: object = {}) => el({ selector: "#t", text: "x", color: "rgb(24, 24, 27)", background: "rgba(0, 0, 0, 0)", ...over });
  const dark = (elements: ReturnType<typeof el>[], theme: "light" | "dark" = "dark") => only(run(PAGE, report(elements, { theme })), "a11y.contrast");
  // The root paints a dark page: dark text fails in the dark theme, light text passes.
  const root = el({ selector: "html", tag: "html", rect: { x: 0, y: 0, w: 1000, h: 1000 }, background: "rgb(11, 11, 15)" });
  expect(dark([root, text()])).toHaveLength(1);
  expect(dark([root, text({ color: "rgb(250, 250, 250)" })])).toEqual([]);
  // The body's background counts when the html element has none.
  const body = el({ selector: "html > body", tag: "body", rect: { x: 0, y: 0, w: 1000, h: 1000 }, background: "rgb(11, 11, 15)" });
  expect(dark([body, text({ color: "rgb(250, 250, 250)" })])).toEqual([]);
  // Nothing painted: the theme's `bg` token (dark value in the dark report), and in the light report its light value.
  expect(dark([text({ color: "rgb(250, 250, 250)" })])).toEqual([]);
  expect(dark([text()])).toHaveLength(1);
  expect(dark([text()], "light")).toEqual([]);
  expect(dark([text({ color: "rgb(250, 250, 250)" })], "light")).toHaveLength(1);
  // No token names the page either: white, as a browser paints an iframe's canvas.
  const bare = { ...tokens, color: { ink: { light: "#000000" } } };
  expect(only(checkBoard(PAGE, bare, report([text()], { theme: "dark" })), "a11y.contrast")).toEqual([]);
  expect(only(checkBoard(PAGE, bare, report([text({ color: "rgb(250, 250, 250)" })], { theme: "dark" })), "a11y.contrast")).toHaveLength(1);
});

test("a11y.contrast: a report's measured page colour is the page behind a transparent body, before the theme's token guess", () => {
  const text = (over: object = {}) => el({ selector: "#t", text: "x", color: "rgb(24, 24, 27)", background: "rgba(0, 0, 0, 0)", ...over });
  const contrastOf = (elements: ReturnType<typeof el>[], over: object) => only(run(PAGE, report(elements, { theme: "dark", ...over })), "a11y.contrast");
  // The dark token is dark, so the guess passes light text; the page the browser rendered was white, so light text fails there.
  expect(contrastOf([text({ color: "rgb(250, 250, 250)" })], {})).toEqual([]);
  expect(contrastOf([text({ color: "rgb(250, 250, 250)" })], { pageBackground: "rgb(255, 255, 255)" })).toHaveLength(1);
  expect(contrastOf([text()], { pageBackground: "rgb(255, 255, 255)" })).toEqual([]);
  // A colour that can't be read, or one that is not opaque, falls back to the guess.
  for (const pageBackground of ["", "nonsense", "rgba(255, 255, 255, 0.5)"]) expect(contrastOf([text({ color: "rgb(250, 250, 250)" })], { pageBackground })).toEqual([]);
});

test("readReport keeps a page colour within its bound and accepts a report without one", () => {
  const raw = { v: 1, board: "a", hash: "h", viewport: { w: 1, h: 1 }, theme: "dark", truncated: false, elements: [] };
  expect(readReport(raw)).not.toHaveProperty("pageBackground");
  expect(readReport({ ...raw, pageBackground: "rgb(18, 18, 18)" })!.pageBackground).toBe("rgb(18, 18, 18)");
  expect(readReport({ ...raw, pageBackground: "x".repeat(500) })!.pageBackground).toHaveLength(200);
  expect(readReport({ ...raw, pageBackground: 7 })).not.toHaveProperty("pageBackground");
});

test("a11y.name: decorative images and hidden elements are not judged", () => {
  const html = '<img id="d" alt="" src="a.png"><div role="presentation"><img id="p" src="b.png"></div><div aria-hidden="true"><button id="h"></button></div><img id="x" src="c.png"><img id="n" role="none" src="d.png">';
  const rep = report([
    el({ selector: "#d", tag: "img", role: "img" }), el({ selector: "#p", tag: "img", role: "img" }), el({ selector: "#h", tag: "button", role: "button", focusable: true }),
    el({ selector: "#x", tag: "img", role: "img" }), el({ selector: "#n", tag: "img", role: "none" }),
  ]);
  expect(only(run(html, rep), "a11y.name").map(f => f.selector)).toEqual(["#p", "#x"]);
  // role=presentation on the image itself, and aria-hidden ancestors, are skipped:
  expect(only(run('<div aria-hidden="true"><img id="p" src="b.png"></div>', report([el({ selector: "#p", tag: "img", role: "img" })])), "a11y.name")).toEqual([]);
});
