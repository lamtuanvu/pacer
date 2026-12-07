import { afterEach, expect, test } from "bun:test";
import { linkSync, existsSync, readFileSync, mkdirSync, mkdtempSync, readdirSync, rmSync, statSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createHash } from "node:crypto";
import { BOARD_FILE_LIMIT, readBoardFile, readIndexFile, resolveInProject, writeIndexFile } from "../src/canvas/files";

const dirs: string[] = [];
function tmp(): string {
  const d = mkdtempSync(join(tmpdir(), "canvas-files-"));
  dirs.push(d);
  return d;
}
afterEach(() => { for (const d of dirs.splice(0)) rmSync(d, { recursive: true, force: true }); });

function code(fn: () => unknown): string | undefined {
  try { fn(); } catch (e) { return (e as { code?: string }).code; }
  return undefined;
}

test("resolveInProject refuses escapes", () => {
  const root = tmp(), outside = tmp();
  writeFileSync(join(outside, "secret.html"), "x");
  symlinkSync(outside, join(root, "link"));
  symlinkSync(join(outside, "secret.html"), join(root, "leaf.html"));
  expect(code(() => resolveInProject(root, "../x.html"))).toBe("invalid_input");
  expect(code(() => resolveInProject(root, join(outside, "secret.html")))).toBe("invalid_input");
  expect(code(() => resolveInProject(root, "link/secret.html"))).toBe("invalid_input");
  expect(code(() => resolveInProject(root, "leaf.html"))).toBe("invalid_input");
  // not-yet-existing paths under an escaping symlink still refuse
  expect(code(() => resolveInProject(root, "link/new/file.html"))).toBe("invalid_input");
  expect(code(() => resolveInProject(root, "new/ok.html"))).toBeUndefined();
});

test("resolveInProject returns the real path for files inside", () => {
  const root = tmp();
  writeFileSync(join(root, "a.html"), "x");
  expect(resolveInProject(root, "a.html").endsWith("/a.html")).toBe(true);
});

test("readBoardFile returns bytes and sha-256, refuses oversize", () => {
  const root = tmp();
  writeFileSync(join(root, "a.html"), "hello");
  const r = readBoardFile(root, "a.html");
  expect("tooLarge" in r).toBe(false);
  if ("bytes" in r) {
    expect(new TextDecoder().decode(r.bytes)).toBe("hello");
    expect(r.hash).toBe(createHash("sha256").update("hello").digest("hex"));
  }
  writeFileSync(join(root, "big.html"), Buffer.alloc(BOARD_FILE_LIMIT + 1, 97));
  expect(readBoardFile(root, "big.html")).toEqual({ tooLarge: true });
  writeFileSync(join(root, "exact.html"), Buffer.alloc(BOARD_FILE_LIMIT, 97));
  expect("bytes" in readBoardFile(root, "exact.html")).toBe(true);
});

test("readBoardFile refuses a symlink", () => {
  const root = tmp(), outside = tmp();
  writeFileSync(join(outside, "s.html"), "x");
  symlinkSync(join(outside, "s.html"), join(root, "s.html"));
  expect(code(() => readBoardFile(root, "s.html"))).toBe("invalid_input");
});

test("writeIndexFile is atomic, 0600 and round-trips", () => {
  const root = tmp();
  const index = { v: 1 as const, name: "demo", boards: [{ id: "a", file: "a.html", title: "A", x: 0, y: 0, w: 1, h: 1, status: "draft" as const }] };
  writeIndexFile(root, index);
  expect(readdirSync(root)).toEqual(["canvas.json"]);
  expect(statSync(join(root, "canvas.json")).mode & 0o777).toBe(0o600);
  const read = readIndexFile(root);
  expect(read.ok).toBe(true);
  writeIndexFile(root, { ...index, name: "two" });
  expect(readdirSync(root)).toEqual(["canvas.json"]);
});

test("readIndexFile reports missing and truncated", () => {
  const root = tmp();
  expect(readIndexFile(root)).toEqual({ ok: false, error: "missing" });
  writeFileSync(join(root, "canvas.json"), '{"v":1,"na');
  const r = readIndexFile(root);
  expect(r.ok).toBe(false);
});

test("project root directory is created 0700 when missing", () => {
  const base = tmp();
  const root = join(base, "design", "demo");
  writeIndexFile(root, { v: 1, name: "demo", boards: [] });
  expect(statSync(root).mode & 0o777).toBe(0o700);
  mkdirSync(join(root, "x"), { recursive: true });
});

test("dangling symlinks are refused (leaf and directory)", () => {
  const root = tmp(), outside = tmp();
  symlinkSync(join(outside, "new.html"), join(root, "leaf.html"));
  symlinkSync(join(outside, "missing-dir"), join(root, "dir"));
  expect(code(() => resolveInProject(root, "leaf.html"))).toBe("invalid_input");
  expect(code(() => resolveInProject(root, "dir/x.html"))).toBe("invalid_input");
});

test("writeIndexFile replaces a canvas.json symlink, not its target", () => {
  const root = tmp();
  writeFileSync(join(root, "target.txt"), "keep");
  symlinkSync(join(root, "target.txt"), join(root, "canvas.json"));
  writeIndexFile(root, { v: 1, name: "demo", boards: [] });
  expect(readFileSync(join(root, "target.txt"), "utf8")).toBe("keep");
  expect(readIndexFile(root).ok).toBe(true);
  expect(readdirSync(root).sort()).toEqual(["canvas.json", "target.txt"]);
});

test("writeIndexFile leaves an existing root's mode alone", () => {
  const root = tmp();
  require("node:fs").chmodSync(root, 0o755);
  writeIndexFile(root, { v: 1, name: "demo", boards: [] });
  expect(statSync(root).mode & 0o777).toBe(0o755);
});

test("hard-linked board files are refused", () => {
  const root = tmp(), outside = tmp();
  writeFileSync(join(outside, "o.html"), "x");
  linkSync(join(outside, "o.html"), join(root, "h.html"));
  expect(code(() => readBoardFile(root, "h.html"))).toBe("invalid_input");
});

test("a directory as board file is invalid_input", () => {
  const root = tmp();
  mkdirSync(join(root, "d.html"));
  expect(code(() => readBoardFile(root, "d.html"))).toBe("invalid_input");
  expect(existsSync(join(root, "d.html"))).toBe(true);
});
