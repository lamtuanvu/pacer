import { expect, test } from "bun:test";
import { canvasIndexSchema, parseIndex } from "../src/canvas/schema";

const board = (id: string, extra: Record<string, unknown> = {}) => ({
  id, file: `${id}.html`, title: id, x: 0, y: 0, w: 400, h: 300, status: "draft", ...extra,
});
const index = (boards: unknown[], extra: Record<string, unknown> = {}) => ({ v: 1, name: "demo", boards, ...extra });

test("a valid index round-trips", () => {
  const value = index([board("a", { section: "s1", viewport: "phone", variantOf: undefined }), board("b", { variantOf: "a" })],
    { sections: [{ id: "s1", title: "One" }], assets: "system" });
  const parsed = parseIndex(JSON.stringify(value));
  expect(parsed.ok).toBe(true);
  if (parsed.ok) expect(JSON.parse(JSON.stringify(parsed.index))).toEqual(JSON.parse(JSON.stringify(value)));
  expect(canvasIndexSchema.safeParse(value).success).toBe(true);
});

test("unknown top-level and board fields are stripped without failing", () => {
  const parsed = parseIndex(JSON.stringify(index([board("a", { extra: 1 })], { future: true })));
  expect(parsed.ok).toBe(true);
  if (!parsed.ok) return;
  expect("future" in parsed.index).toBe(false);
  expect("extra" in parsed.index.boards[0]!).toBe(false);
});

test("v: 2 fails and the error names the version", () => {
  const parsed = parseIndex(JSON.stringify({ ...index([]), v: 2 }));
  expect(parsed.ok).toBe(false);
  if (!parsed.ok) expect(parsed.error).toContain("2");
});

test("board ids must match the pattern and be unique", () => {
  for (const id of ["A", "-a", "a b", "a/b", "", "a".repeat(65)]) {
    expect(parseIndex(JSON.stringify(index([board(id, { file: "x.html" })]))).ok).toBe(false);
  }
  expect(parseIndex(JSON.stringify(index([board("a".repeat(64))]))).ok).toBe(true);
  const dup = parseIndex(JSON.stringify(index([board("a"), board("a", { file: "other.html" })])));
  expect(dup.ok).toBe(false);
});

test("file must end in .html and contain no .. segment", () => {
  for (const file of ["a.txt", "a", "../a.html", "x/../a.html", "x\\..\\a.html"]) {
    expect(parseIndex(JSON.stringify(index([board("a", { file })]))).ok).toBe(false);
  }
  expect(parseIndex(JSON.stringify(index([board("a", { file: "sub/a.html" })]))).ok).toBe(true);
});

test("variantOf must name an existing board", () => {
  expect(parseIndex(JSON.stringify(index([board("a", { variantOf: "nope" })]))).ok).toBe(false);
  expect(parseIndex(JSON.stringify(index([board("a"), board("b", { variantOf: "a" })]))).ok).toBe(true);
});

test("invalid json and bad status are rejected", () => {
  expect(parseIndex("{").ok).toBe(false);
  expect(parseIndex(JSON.stringify(index([board("a", { status: "done" })]))).ok).toBe(false);
});

test("defence in depth: absolute file, self variant, non-positive size", () => {
  expect(parseIndex(JSON.stringify(index([board("a", { file: "/etc/a.html" })]))).ok).toBe(false);
  expect(parseIndex(JSON.stringify(index([board("a", { variantOf: "a" })]))).ok).toBe(false);
  expect(parseIndex(JSON.stringify(index([board("a", { w: 0 })]))).ok).toBe(false);
  expect(parseIndex(JSON.stringify(index([board("a", { h: -1 })]))).ok).toBe(false);
});
