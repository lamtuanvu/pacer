/**
 * Call-scoped directory trees (`fs.tree`).
 *
 * The call holds a descriptor of each granted root. Every path is opened one component at a time from that descriptor
 * with `O_NOFOLLOW`, so a link, or a parent swapped for one, cannot lead outside: the open fails. What this cannot stop
 * is another process of the same user moving a directory out of the tree while an operation holds it open. The
 * operation then finishes in a directory that was inside the tree when it was opened.
 *
 * A hard link to a file outside is told by its link count, looked up by name after the open and again after the read.
 * Two ways past it remain. A process that may move the outside file can move it in and back. And the kernel does not
 * look up a name and its link count in one step: a process that keeps making and removing the link can, rarely, slip
 * through both lookups and get the file read.
 *
 * This limits what the host does for a plugin. The plugin process itself is not sandboxed (ADR 0016).
 */
import { randomUUID } from "node:crypto";
import * as fs from "node:fs";
import { constants as osConstants } from "node:os";
import { dirname, join, sep } from "node:path";
import { CoreError } from "../core/errors";
import type { Ctx } from "../types";
import type { CallAuthority } from "./authority";
import { NativeWriteError, writeNative, WRITE_CLOEXEC, WRITE_DIRECTORY, WRITE_OPEN } from "./write-native";
import {
  TREE_DEPTH_MAX, TREE_LIST_MAX, TREE_LIST_MAX_BYTES, TREE_PATH_MAX_BYTES, TREE_READ_MAX_BYTES, TREE_SCAN_MAX, TREE_WRITE_MAX_BYTES,
  type TreeMode,
} from "./tree-protocol";

export interface TreeIdentity { dev: number; ino: number }
/** A granted root, as `issueTrees` (`tree-grant.ts`) checked it: `path` is its real path. */
export interface TreeResource { name: string; path: string; mode: TreeMode; identity: TreeIdentity }

interface Tree extends TreeResource { handle: string; fd: number }
interface State { trees: Tree[]; active?: Promise<unknown> }
const states = new WeakMap<CallAuthority, State>();

function denied(message: string): never { throw new CoreError("capability_denied", message); }
function invalid(message: string): never { throw new CoreError("invalid_input", message); }

export const sameIdentity = (a: TreeIdentity, b: TreeIdentity) => a.dev === b.dev && a.ino === b.ino;

const VCS_NAMES = new Set([".git", ".hg", ".svn", ".jj", ".sl", ".bzr"]);
/** Code points HFS+ ignores when it compares names. */
const IGNORED_IN_NAMES = /[\u200c-\u200f\u202a-\u202e\u206a-\u206f\ufeff]/g;

/** Whether a file system could take `name` for `.git` or another version-control folder: case, ignored and trailing characters, short names. */
export function isVcsName(name: string): boolean {
  const folded = name.normalize("NFKC").replace(IGNORED_IN_NAMES, "").toLowerCase().replace(/[. ]+$/, "");
  return VCS_NAMES.has(folded) || /^git~\d+$/.test(folded);
}

/** The components of a path inside a tree; the empty path is the root itself. */
export function treeParts(path: string): string[] {
  if (path === "") return [];
  if (!path.isWellFormed() || path.includes("\0")) return invalid("path is not valid text");
  if (Buffer.byteLength(path) > TREE_PATH_MAX_BYTES) return invalid(`path is over ${TREE_PATH_MAX_BYTES} bytes`);
  const parts = path.split("/");
  if (parts.length > TREE_DEPTH_MAX) return invalid(`path is over ${TREE_DEPTH_MAX} levels deep`);
  for (const part of parts) {
    // `..namedfork` is the macOS alias of a resource fork.
    if (part === "" || part === "." || part === ".." || part.toLowerCase() === "..namedfork")
      return denied("path must be relative and stay inside the granted directory");
    if (isVcsName(part)) return denied("version-control data is not available in a granted directory");
  }
  return parts;
}

const errnoOf = (error: unknown) => error instanceof NativeWriteError ? error.errno : undefined;
const ENOENT = 2, EEXIST = 17;
/** Failures of the disk, not of the path: told apart so a full or read-only disk is not reported as a link. */
const DISK_ERRORS = new Map((["ENOSPC", "EDQUOT", "EROFS", "EIO"] as const).flatMap(name => {
  const errno = (osConstants.errno as Record<string, number | undefined>)[name];
  return errno === undefined ? [] : [[errno, name] as const];
}));

function refused(error: unknown): never {
  if (error instanceof CoreError) throw error;
  if (errnoOf(error) === ENOENT) throw new CoreError("not_found", "no such file or directory in the granted directory");
  const disk = DISK_ERRORS.get(errnoOf(error) ?? -1);
  if (disk) throw new CoreError("plugin_unavailable", `file operation failed (${disk})`);
  if (error instanceof NativeWriteError) return denied("path is a link, has the wrong type or cannot be opened");
  throw new CoreError("plugin_unavailable", `file operation failed (${(error as NodeJS.ErrnoException).code ?? "unknown"})`);
}

/** Run `action`, closing `fd` if it throws. */
function closeOnError<T>(fd: number, action: () => T): T {
  try { return action(); }
  catch (error) { fs.closeSync(fd); throw error; }
}

/** Refuse a hard link. By name, because the descriptor of a link removed since the open shows only the outside file's own name. */
function assertOwnFile(parent: number, name: string, stat: fs.Stats): void {
  const named = writeNative().statAt(parent, name);
  if (Number(named.ino) !== stat.ino) throw new CoreError("conflict", "file changed while it was opened");
  if (named.links !== 1 || stat.nlink !== 1) denied("hard-linked files are not available in a granted directory");
}

/** Open `name` in `parent` without following a link, and refuse what is not this tree's own plain content. */
function openEntry(parent: number, name: string, directory: boolean): number {
  const fd = writeNative().openAt(parent, name, directory ? WRITE_DIRECTORY : WRITE_OPEN);
  return closeOnError(fd, () => {
    const stat = fs.fstatSync(fd);
    if (directory ? !stat.isDirectory() : !stat.isFile()) denied(directory ? "path component is not a directory" : "path is not a regular file");
    if (!directory) assertOwnFile(parent, name, stat);
    if (stat.dev !== fs.fstatSync(parent).dev) denied("path is on another volume");
    // Whatever spelling the file system accepts, this is `.git` when it is the same object as `.git`.
    let git: number | undefined;
    try { git = writeNative().openAt(parent, ".git", WRITE_OPEN); } catch { /* no such entry, or a link */ }
    if (git !== undefined) {
      const same = closeOnError(git, () => sameIdentity(fs.fstatSync(git), stat));
      fs.closeSync(git);
      if (same) denied("version-control data is not available in a granted directory");
    }
    return fd;
  });
}

/** A new descriptor of the directory at `parts` below `root`; the caller closes it. */
export function openTreeDirectory(root: number, parts: readonly string[], create = false): number {
  // A fresh open of the root: a duplicate would share its read position.
  let current = writeNative().openAt(root, ".", WRITE_DIRECTORY);
  for (const part of parts) {
    const parent = current;
    current = closeOnError(parent, () => {
      try { return openEntry(parent, part, true); }
      catch (error) {
        if (!create || errnoOf(error) !== ENOENT) throw error;
        try { writeNative().mkdirAt(parent, part, 0o777); }
        catch (failure) { if (errnoOf(failure) !== EEXIST) throw failure; }
        return openEntry(parent, part, true);
      }
    });
    fs.closeSync(parent);
  }
  return current;
}

const missing = (error: unknown) => ["ENOENT", "ENOTDIR"].includes((error as NodeJS.ErrnoException).code ?? "");

/** Whether `identity` is `path` or one of the directories above it. Throws when that cannot be told; a missing `path` is not. */
function atOrAbove(identity: TreeIdentity, path: string): boolean {
  let current: string;
  try { current = fs.realpathSync.native(path); } catch (error) { if (missing(error)) return false; throw error; }
  for (;;) {
    if (sameIdentity(fs.statSync(current), identity)) return true;
    const parent = dirname(current);
    if (parent === current) return false;
    current = parent;
  }
}

/** Refuse what is never granted, whoever asks: the user's home, version-control data, and pacer's own state but for one task's worktree. */
export function assertGrantable(ctx: Pick<Ctx, "home" | "pacerHome">, path: string, identity: TreeIdentity): void {
  if (path.split(sep).some(isVcsName)) denied(`cannot grant ${path}: it is version-control data`);
  try {
    for (const home of [ctx.home, ctx.pacerHome])
      if (atOrAbove(identity, home)) denied(`cannot grant ${path}: it contains the home directory`);
    let pacerHome: string;
    try { pacerHome = fs.realpathSync.native(ctx.pacerHome); } catch (error) { if (missing(error)) return; throw error; }
    if (!atOrAbove(fs.statSync(pacerHome), path)) return;
    const worktrees = join(pacerHome, "worktrees") + sep;
    if (!path.startsWith(worktrees) || path.slice(worktrees.length).split(sep).length < 2) denied(`cannot grant ${path}: it is pacer's own data`);
  } catch (error) {
    if (error instanceof CoreError) throw error;
    denied(`cannot grant ${path}: the home directory cannot be checked`);
  }
}

/** Pin the call's granted roots. Issuance only; fails the call when a root changed since it was issued. */
export function prepareTreeAuthority(authority: CallAuthority): void {
  authority.assertActive();
  const issued = authority.resources.trees ?? [];
  if (!issued.length || states.has(authority)) return;
  const state: State = { trees: [] };
  authority.onRevoke(async () => {
    states.delete(authority);
    await state.active?.catch(() => {});
    for (const tree of state.trees.splice(0)) fs.closeSync(tree.fd);
  });
  for (const resource of issued) {
    let fd: number;
    try { fd = fs.openSync(resource.path, WRITE_DIRECTORY); }
    catch { return denied("granted directory is not available"); }
    const tree: Tree = { ...resource, handle: randomUUID(), fd };
    state.trees.push(tree);
    rootCurrent(tree);
    // Again here, so resources that did not come from `withTrees` pass the same checks.
    assertGrantable(authority.ctx, tree.path, tree.identity);
  }
  states.set(authority, state);
}

function rootCurrent(tree: Tree): void {
  let current = false;
  try {
    current = fs.realpathSync.native(tree.path) === tree.path && sameIdentity(tree.identity, fs.lstatSync(tree.path))
      && sameIdentity(tree.identity, fs.fstatSync(tree.fd));
  } catch { /* gone */ }
  if (!current) denied("granted directory changed since the call started");
}

const kindOf = (stat: fs.Stats) => stat.isFile() ? "file" : stat.isDirectory() ? "directory" : "other";
type Kind = "file" | "directory" | "symlink" | "other";

function entryKind(directory: number, name: Buffer, type: number): Kind {
  if (type === 8) return "file";
  if (type === 4) return "directory";
  if (type === 10) return "symlink";
  if (type !== 0) return "other";
  // The file system does not report types: look without following a link or waiting on a special file.
  try {
    const fd = writeNative().openAt(directory, name, WRITE_OPEN);
    const kind = closeOnError(fd, () => kindOf(fs.fstatSync(fd)));
    fs.closeSync(fd);
    return kind;
  } catch { return "other"; }
}

function list(authority: CallAuthority, tree: Tree, parts: string[], after: string | undefined, limit: number): unknown {
  const directory = openTreeDirectory(tree.fd, parts);
  try {
    const from = after === undefined ? undefined : Buffer.from(after);
    const found: { bytes: Buffer; name: string; type: number }[] = [];
    let scanned = 0, skipped = 0;
    for (const { name: bytes, type } of writeNative().dirents(directory)) {
      if (++scanned > TREE_SCAN_MAX) throw new CoreError("too_large", `directory has over ${TREE_SCAN_MAX} entries`);
      let name: string;
      try { name = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes); }
      catch { skipped++; continue; }
      if (isVcsName(name) || (from && Buffer.compare(bytes, from) <= 0)) continue;
      found.push({ bytes, name, type });
    }
    found.sort((a, b) => Buffer.compare(a.bytes, b.bytes));
    const entries: { name: string; kind: Kind }[] = [];
    let size = 0, next: string | undefined;
    for (const { bytes, name, type } of found) {
      const entry = { name, kind: entryKind(directory, bytes, type) };
      size += Buffer.byteLength(JSON.stringify(entry)) + 1;
      if (entries.length === limit || size > TREE_LIST_MAX_BYTES) { next = entries.at(-1)!.name; break; }
      entries.push(entry);
    }
    authority.assertActive();
    return { entries, ...(next === undefined ? {} : { next }), skipped };
  } finally { fs.closeSync(directory); }
}

const readAt = (fd: number, buffer: Buffer, offset: number, position: number) => new Promise<number>((resolve, reject) =>
  fs.read(fd, buffer, offset, buffer.length - offset, position + offset, (error, count) => error ? reject(error) : resolve(count)));

async function read(authority: CallAuthority, tree: Tree, parts: string[], offset: number, length: number): Promise<unknown> {
  const name = parts.at(-1)!, directory = openTreeDirectory(tree.fd, parts.slice(0, -1));
  try {
    const file = openEntry(directory, name, false);
    try {
      const before = fs.fstatSync(file);
      const bytes = Buffer.alloc(Math.min(length, Math.max(0, before.size - offset)));
      for (let count = 0; count < bytes.length;) {
        const read = await readAt(file, bytes, count, offset);
        authority.assertActive();
        if (!read) throw new CoreError("conflict", "file changed during the read");
        count += read;
      }
      const after = fs.fstatSync(file);
      if (after.size !== before.size || after.mtimeMs !== before.mtimeMs) throw new CoreError("conflict", "file changed during the read");
      // A second lookup: the first can just miss a link being removed.
      assertOwnFile(directory, name, after);
      return { base64: bytes.toString("base64"), size: before.size, mtimeMs: before.mtimeMs };
    } finally { fs.closeSync(file); }
  } finally { fs.closeSync(directory); }
}

function write(authority: CallAuthority, tree: Tree, parts: string[], bytes: Buffer): unknown {
  const name = parts.at(-1)!, parents = parts.slice(0, -1);
  const directory = openTreeDirectory(tree.fd, parents, true);
  try {
    let mode = 0o666 & ~process.umask();
    try {
      const existing = openEntry(directory, name, false);
      mode = closeOnError(existing, () => fs.fstatSync(existing).mode & 0o777);
      fs.closeSync(existing);
      // A file nobody may write is not replaced, as a plain write to it would fail.
      if (!(mode & 0o222)) denied("file is read-only");
    } catch (error) { if (errnoOf(error) !== ENOENT) throw error; }
    const native = writeNative(), staged = `.pacer-write-${randomUUID()}.tmp`;
    const file = native.openAt(directory, staged,
      fs.constants.O_WRONLY | fs.constants.O_CREAT | fs.constants.O_EXCL | fs.constants.O_NOFOLLOW | WRITE_CLOEXEC, 0o600);
    let published = false;
    try {
      fs.fchmodSync(file, mode);
      for (let offset = 0; offset < bytes.length;) offset += fs.writeSync(file, bytes, offset, bytes.length - offset, offset);
      fs.fsyncSync(file);
      // The directory is still where the path leads, inside the tree.
      rootCurrent(tree);
      const again = openTreeDirectory(tree.fd, parents);
      const kept = closeOnError(again, () => sameIdentity(fs.fstatSync(again), fs.fstatSync(directory)));
      fs.closeSync(again);
      if (!kept) throw new CoreError("conflict", "directory changed during the write");
      authority.assertActive();
      native.renameAt(directory, staged, directory, name);
      published = true;
    } finally {
      fs.closeSync(file);
      // Removing the staged file can fail too; the write's own error is the one to report.
      if (!published) try { native.unlinkAt(directory, staged, false); } catch { /* left behind as a hidden .tmp file */ }
    }
    return { bytes: bytes.length };
  } finally { fs.closeSync(directory); }
}

function decoded(base64: string): Buffer {
  const bytes = Buffer.from(base64, "base64");
  if (bytes.toString("base64") !== base64) return invalid("base64 is not canonical");
  if (bytes.length > TREE_WRITE_MAX_BYTES) throw new CoreError("too_large", `a write is at most ${TREE_WRITE_MAX_BYTES} bytes`);
  return bytes;
}

async function run(authority: CallAuthority, state: State, method: string, params: Record<string, unknown>): Promise<unknown> {
  const tree = state.trees.find(candidate => candidate.handle === params.tree);
  if (!tree) return denied("that directory was not granted to this call");
  const parts = treeParts((params.path as string | undefined) ?? "");
  if (method !== "capability.fs.tree.list" && !parts.length) return invalid("path names the granted directory itself");
  try {
    rootCurrent(tree);
    switch (method) {
      case "capability.fs.tree.list":
        return list(authority, tree, parts, params.after as string | undefined, (params.limit as number | undefined) ?? TREE_LIST_MAX);
      case "capability.fs.tree.read":
        return await read(authority, tree, parts, (params.offset as number | undefined) ?? 0, (params.length as number | undefined) ?? TREE_READ_MAX_BYTES);
      case "capability.fs.tree.write":
        if (tree.mode !== "read-write") return denied("that directory was granted read-only");
        return write(authority, tree, parts, decoded(params.base64 as string));
      default: throw new CoreError("unknown_op", "unknown tree method");
    }
  } catch (error) { return refused(error); }
}

/** Answer one `capability.fs.tree.*` request of the owning call; `params` already match the method's schema. */
export async function answerTree(authority: CallAuthority, method: string, params: Record<string, unknown>): Promise<unknown> {
  authority.assertGranted("fs.tree");
  const state = states.get(authority) ?? denied("no directory was granted to this call");
  if (method === "capability.fs.tree.roots")
    return { trees: state.trees.map(({ handle, name, path, mode }) => ({ tree: handle, name, path, mode })) };
  const operation = run(authority, state, method, params);
  state.active = operation;
  try { return await operation; } finally { state.active = undefined; }
}
