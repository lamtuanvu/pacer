import { describe, expect, test } from "bun:test";
import { type Anchor, type ElementHit, anchorFromHit, anchorSchema, locate } from "../src/canvas/anchor";

const where = { board: "home", view: "base", file: "home.html" };
const hit: ElementHit = { selector: "h1.title", text: "Welcome back, team", rect: { x: 100, y: 200, w: 400, h: 50 } };
const none = { bySelector: () => null, byText: () => null };

describe("anchorFromHit", () => {
  test("stores the point relative to the element", () => {
    const a = anchorFromHit(where, hit, { x: 300, y: 225 });
    expect(a.relX).toBeCloseTo(0.5);
    expect(a.relY).toBeCloseTo(0.5);
    expect(a.selector).toBe("h1.title");
    expect(a.text).toBe("Welcome back, team");
    expect(a.boardX).toBe(300);
    expect(a.boardY).toBe(225);
    expect(a.view).toBe("base");
    expect(a.file).toBe("home.html");
  });

  test("clamps the relative offset to 0 to 1", () => {
    const a = anchorFromHit(where, hit, { x: 50, y: 900 });
    expect(a.relX).toBe(0);
    expect(a.relY).toBe(1);
  });

  test("keeps only the board point when there is no element", () => {
    const a = anchorFromHit(where, null, { x: 7, y: 8 });
    expect(a).toEqual({ ...where, boardX: 7, boardY: 8 });
  });
});

describe("locate", () => {
  test("returns element when the selector matches and its text still starts with the snippet", () => {
    const a = anchorFromHit(where, hit, { x: 300, y: 225 });
    const found = locate(a, { bySelector: (s) => (s === "h1.title" ? { ...hit, text: "Welcome back, team!" } : null), byText: () => null });
    expect(found.found).toBe("element");
    expect(found.x).toBeCloseTo(300);
    expect(found.y).toBeCloseTo(225);
  });

  test("returns text when only the snippet is found elsewhere", () => {
    const a = anchorFromHit(where, hit, { x: 300, y: 225 });
    const moved: ElementHit = { selector: "h2.other", text: "Welcome back, team", rect: { x: 0, y: 0, w: 200, h: 100 } };
    const found = locate(a, { bySelector: () => null, byText: (t) => (t === "Welcome back, team" ? moved : null) });
    expect(found.found).toBe("text");
    expect(found.x).toBeCloseTo(100);
    expect(found.y).toBeCloseTo(50);
  });

  test("falls back to the stored board point when neither is found", () => {
    const a = anchorFromHit(where, hit, { x: 300, y: 225 });
    expect(locate(a, none)).toEqual({ x: 300, y: 225, found: "point" });
  });

  test("selector hit whose text changed somewhere else falls through to the snippet search", () => {
    const a = anchorFromHit(where, hit, { x: 300, y: 225 });
    // Another element now answers to the selector (siblings moved), far from where the comment was.
    const other: ElementHit = { ...hit, text: "Something else", rect: { x: 100, y: 900, w: 400, h: 50 } };
    expect(locate(a, { bySelector: () => other, byText: () => null }).found).toBe("point");
    // The old text elsewhere wins over the selector.
    const moved: ElementHit = { selector: "h2.other", text: "Welcome back, team", rect: { x: 0, y: 0, w: 200, h: 100 } };
    expect(locate(a, { bySelector: () => ({ ...hit, text: "Hello" }), byText: () => moved }).found).toBe("text");
  });

  test("the element whose text changed where the comment was (a requested text change) is still the element", () => {
    // The e2e case: a comment on "Sign up", the agent changed it to "Create account" as asked.
    const button: ElementHit = { selector: "html > body > main > form > button:nth-of-type(1)", text: "Sign up", rect: { x: 577, y: 520, w: 120, h: 40 } };
    const a = anchorFromHit(where, button, { x: 600, y: 540 });
    const renamed: ElementHit = { ...button, text: "Create account", rect: { x: 577, y: 520, w: 170, h: 40 } };
    const found = locate(a, { bySelector: () => renamed, byText: () => null });
    expect(found.found).toBe("retext");
    expect(found.x).toBeCloseTo(577 + (23 / 120) * 170);
    expect(found.y).toBeCloseTo(540);
  });

  test("never throws on a point-only anchor", () => {
    const a: Anchor = { ...where, boardX: 1, boardY: 2 };
    expect(locate(a, none)).toEqual({ x: 1, y: 2, found: "point" });
  });
});

describe("anchorSchema", () => {
  test("accepts an anchor made from a hit", () => {
    const a = anchorFromHit(where, hit, { x: 300, y: 225 });
    expect(anchorSchema.parse(a)).toEqual(a);
  });

  test("rejects a selector over 512 characters", () => {
    const a = { ...where, selector: "x".repeat(513), boardX: 0, boardY: 0 };
    expect(anchorSchema.safeParse(a).success).toBe(false);
  });

  test("rejects a text snippet over 200 characters and an out-of-range offset", () => {
    expect(anchorSchema.safeParse({ ...where, text: "x".repeat(201), boardX: 0, boardY: 0 }).success).toBe(false);
    expect(anchorSchema.safeParse({ ...where, relX: 1.5, boardX: 0, boardY: 0 }).success).toBe(false);
  });
});
