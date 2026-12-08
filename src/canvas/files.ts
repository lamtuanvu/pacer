// Jailed access to a design project folder (design/<name>/). Paths are checked with
// realpath; board files open with O_NOFOLLOW and a hard byte cap; the index is
// written atomically (O_EXCL temp then rename), mode 0600, directories 0700 (SEC-7).
import {
  closeSync, constants, fstatSync, fsyncSync, lstatSync, mkdirSync, openSync, readSync, realpathSync,
  renameSync, unlinkSync, writeSync,
} from "node:fs";
import { basename, dirname, isAbsolute, join, resolve, sep } from "node:path";
import { createHash, randomBytes } from "node:crypto";
import { CoreError } from "../core/errors";
import { parseIndex, type CanvasIndex } from "./schema";

export const BOARD_FILE_LIMIT = 5 * 1024 * 1024;
/** Shared assets (fonts, images) may be larger than boards (ruling R16): export and preview both use this cap. */
export const ASSET_FILE_LIMIT = 64 * 1024 * 1024;
const INDEX_FILE = "canvas.json";
const READ_CHUNK = 64 * 1024;

function escape(): never {
  throw new CoreError("invalid_input", "path is outside the project folder");
}

function within(real: string, root: string): boolean {
  return real === root || real.startsWith(root + sep);
}

/** Resolves a project-relative path to an absolute real path inside the project root.
 *  Works for paths that do not exist yet: the deepest existing parent is realpath'd. */
export function resolveInProject(root: string, rel: string): string {
  if (typeof rel !== "string" || !rel || rel.includes("\0")) throw new CoreError("invalid_input", "path is required");
  if (isAbsolute(rel) || rel.split(/[/\\]/).includes("..")) escape();
  let realRoot: string;
  try {
    realRoot = realpathSync(root);
  } catch {
    throw new CoreError("not_found", "project folder not found");
  }
  const target = resolve(realRoot, rel);
  if (!within(target, realRoot)) escape();
  // Walk up to the deepest existing ancestor (the target itself may be a symlink).
  let existing = target;
  const tail: string[] = [];
  for (;;) {
    try {
      const real = realpathSync(existing);
      if (!within(real, realRoot)) escape();
      return tail.length ? join(real, ...tail) : real;
    } catch (e) {
      if (e instanceof CoreError) throw e;
      const code = (e as NodeJS.ErrnoException).code;
      if (code === "ELOOP") escape();
      if (code === "ENOENT") {
        // A link whose target is missing still exists: refuse it rather than walk past it.
        try { lstatSync(existing); escape(); } catch (le) {
          if (le instanceof CoreError) throw le;
          if ((le as NodeJS.ErrnoException).code !== "ENOENT" && (le as NodeJS.ErrnoException).code !== "ENOTDIR") escape();
        }
      }
      if (code !== "ENOENT" && code !== "ENOTDIR") throw new CoreError("invalid_input", "path cannot be resolved");
      const parent = dirname(existing);
      if (parent === existing) escape();
      tail.unshift(basename(existing));
      existing = parent;
    }
  }
}

function readCapped(path: string, limit: number): Uint8Array | { tooLarge: true } {
  let fd: number;
  try {
    fd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  } catch (e) {
    const code = (e as NodeJS.ErrnoException).code;
    if (code === "ENOENT") throw new CoreError("not_found", "file not found");
    if (code === "ELOOP" || code === "EISDIR" || code === "EMLINK") throw new CoreError("invalid_input", "file must be a regular file inside the project");
    throw e;
  }
  try {
    const st = fstatSync(fd);
    if (!st.isFile()) throw new CoreError("invalid_input", "file must be a regular file inside the project");
    if (st.nlink > 1) throw new CoreError("invalid_input", "file has multiple hard links and may point outside the project");
    if (st.size > limit) return { tooLarge: true };
    const chunks: Buffer[] = [];
    let total = 0;
    for (;;) {
      const buf = Buffer.allocUnsafe(READ_CHUNK);
      const n = readSync(fd, buf, 0, READ_CHUNK, null);
      if (n === 0) break;
      total += n;
      if (total > limit) return { tooLarge: true };
      chunks.push(buf.subarray(0, n));
    }
    return new Uint8Array(Buffer.concat(chunks, total));
  } finally {
    closeSync(fd);
  }
}

export function readBoardFile(root: string, rel: string, limit = BOARD_FILE_LIMIT): { bytes: Uint8Array; hash: string } | { tooLarge: true } {
  const path = resolveInProject(root, rel);
  const bytes = readCapped(path, limit);
  if ("tooLarge" in bytes) return bytes;
  return { bytes, hash: createHash("sha256").update(bytes).digest("hex") };
}

export function readIndexFile(root: string): ReturnType<typeof parseIndex> | { ok: false; error: "missing" } {
  let bytes: Uint8Array | { tooLarge: true };
  try {
    bytes = readCapped(resolveInProject(root, INDEX_FILE), BOARD_FILE_LIMIT);
  } catch (e) {
    if (e instanceof CoreError && e.code === "not_found") return { ok: false, error: "missing" };
    if (e instanceof CoreError) return { ok: false, error: e.message };
    throw e;
  }
  if ("tooLarge" in bytes) return { ok: false, error: "canvas.json is too large" };
  return parseIndex(new TextDecoder().decode(bytes));
}

export function writeIndexFile(root: string, index: CanvasIndex): void {
  // The project folder belongs to the user: create it 0700 if missing, never chmod an existing one.
  mkdirSync(root, { recursive: true, mode: 0o700 });
  const realRoot = realpathSync(root);
  // Rename replaces a canvas.json symlink itself, never its target.
  const dest = join(realRoot, INDEX_FILE);
  const tmp = join(realRoot, `.${INDEX_FILE}.${randomBytes(6).toString("hex")}.tmp`);
  const data = Buffer.from(`${JSON.stringify(index, null, 2)}\n`);
  const fd = openSync(tmp, constants.O_WRONLY | constants.O_CREAT | constants.O_EXCL, 0o600);
  try {
    let off = 0;
    while (off < data.length) off += writeSync(fd, data, off);
    fsyncSync(fd);
    closeSync(fd);
    renameSync(tmp, dest);
    const dfd = openSync(realRoot, "r");
    try { fsyncSync(dfd); } finally { closeSync(dfd); }
  } catch (e) {
    try { closeSync(fd); } catch { /* already closed */ }
    try { unlinkSync(tmp); } catch { /* */ }
    throw e;
  }
}
