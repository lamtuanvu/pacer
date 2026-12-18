import { afterEach, describe, expect, spyOn, test } from "bun:test";
import * as fs from "node:fs";
import { createServer } from "node:net";
import { dirname, join } from "node:path";
import { createCallAuthority, type CallAuthority } from "../src/plugins/authority";
import { answerTree, isVcsName, prepareTreeAuthority } from "../src/plugins/capability-tree";
import { answerCapability } from "../src/plugins/host";
import { MAX_LINE_BYTES } from "../src/plugins/lines";
import { CAPABILITY_METHODS, manifestSchema } from "../src/plugins/protocol";
import { callerTrees, withTrees, type TreeRequest } from "../src/plugins/tree-grant";
import {
  CALL_TREES_MAX, TREE_DEPTH_MAX, TREE_LIST_MAX, TREE_LIST_MAX_BYTES, TREE_PATH_MAX_BYTES, TREE_READ_MAX_BYTES, TREE_SCAN_MAX, TREE_WRITE_MAX_BYTES,
} from "../src/plugins/tree-protocol";
import { libcNames, NativeWriteError, writeNative } from "../src/plugins/write-native";
import { constants as osConstants } from "node:os";
import { createTrees } from "../packages/plugin-sdk/src/trees";
import { fakeCtx, tmpDir } from "./helpers";

const manifest = manifestSchema.parse({ id: "fx-tree", version: "1.0.0", publisher: "test", host: ">=1.13.0",
  contributes: { diagnostic: {} }, capabilities: [{ name: "fs.tree" }], reentrant: true, tier: "free" });

const owners: CallAuthority[] = [];
const spies: { mockRestore(): void }[] = [];
afterEach(async () => {
  for (const spy of spies.splice(0)) spy.mockRestore();
  await Promise.all(owners.splice(0).map(owner => owner.revoke()));
});

function base() {
  const top = fs.realpathSync.native(tmpDir());
  const home = join(top, "home"), root = join(top, "tree"), outside = join(top, "outside");
  for (const directory of [home, join(home, ".pacer"), root, outside]) fs.mkdirSync(directory);
  fs.writeFileSync(join(outside, "secret"), "secret");
  const ctx = fakeCtx({ home, pacerHome: join(home, ".pacer") });
  return { top, home, root, outside, ctx };
}

function issue(ctx: ReturnType<typeof fakeCtx>, requests: TreeRequest[], grants = ["fs.tree"]) {
  const owner = createCallAuthority(ctx, withTrees(ctx, requests) ?? { reads: [], commands: [], stores: [] }, { grants, deadlineMs: Date.now() + 60_000 });
  owners.push(owner);
  prepareTreeAuthority(owner);
  return owner;
}

const ask = (ctx: ReturnType<typeof fakeCtx>, owner: CallAuthority | undefined, method: string, params: unknown) =>
  answerCapability(ctx, { id: "fx-tree", manifest }, `capability.fs.tree.${method}`, params, owner) as Promise<any>;

async function fixture(mode: "read" | "read-write" = "read-write") {
  const f = base();
  const owner = issue(f.ctx, [{ name: "worktree", root: f.root, mode }]);
  const { trees: [{ tree }] } = await ask(f.ctx, owner, "roots", {});
  const call = (method: string, params: object) => ask(f.ctx, owner, method, { tree, ...params });
  return { ...f, owner, tree: tree as string, call,
    list: (path = "") => call("list", { path }), read: (path: string) => call("read", { path }),
    write: (path: string, text = "new") => call("write", { path, base64: Buffer.from(text).toString("base64") }) };
}
type Fixture = Awaited<ReturnType<typeof fixture>>;

async function code(action: Promise<unknown>): Promise<string> {
  try { await action; } catch (error) { return (error as { code?: string }).code ?? String(error); }
  return "ok";
}
/** Every operation on `path` is refused with `expected`. */
async function refusedEverywhere(f: Fixture, path: string, expected = "capability_denied") {
  for (const action of [f.read, f.write, f.list]) expect([path, await code(action(path))]).toEqual([path, expected]);
}
/** Act just before or after one native open of `name`, once. */
function atOpen(name: string, when: "before" | "after", act: () => void) {
  const native = writeNative(), real = native.openAt;
  let done = false;
  const spy = spyOn(native, "openAt").mockImplementation((...args: Parameters<typeof real>) => {
    const hit = !done && (name.endsWith("*") ? String(args[1]).startsWith(name.slice(0, -1)) : args[1] === name);
    if (hit) done = true;
    if (hit && when === "before") act();
    const fd = real.apply(native, args);
    if (hit && when === "after") act();
    return fd;
  });
  spies.push(spy);
  return () => done;
}
const inside = (directory: string) => fs.readdirSync(directory).sort();

describe("a read-write tree", () => {
  test("names its root and reads, lists and writes inside it", async () => {
    const f = await fixture();
    expect(await ask(f.ctx, f.owner, "roots", {})).toEqual({ trees: [{ tree: f.tree, name: "worktree", path: f.root, mode: "read-write" }] });
    expect(await f.write("a/b/new.txt", "héllo")).toEqual({ bytes: 6 });
    const read = await f.read("a/b/new.txt");
    expect(Buffer.from(read.base64, "base64").toString()).toBe("héllo");
    expect(read.size).toBe(6);
    fs.symlinkSync(f.outside, join(f.root, "link"));
    fs.writeFileSync(join(f.root, "z"), "");
    {
      expect(await f.list()).toEqual({ entries: [{ name: "a", kind: "directory" }, { name: "link", kind: "symlink" }, { name: "z", kind: "file" }], skipped: 0 });
      expect(await f.list("a")).toEqual({ entries: [{ name: "b", kind: "directory" }], skipped: 0 });
    }
  });

  test("a write replaces the file whole, keeps its mode and leaves no staging file", async () => {
    const f = await fixture(), file = join(f.root, "run.sh");
    fs.writeFileSync(file, "old", { mode: 0o755 });
    fs.chmodSync(file, 0o755);
    const before = fs.statSync(file).ino, reader = fs.openSync(file, "r");
    await f.write("run.sh", "new text");
    expect(fs.readFileSync(reader, "utf8")).toBe("old");
    fs.closeSync(reader);
    expect(fs.readFileSync(file, "utf8")).toBe("new text");
    expect(fs.statSync(file).ino).not.toBe(before);
    expect(fs.statSync(file).mode & 0o777).toBe(0o755);
    expect(inside(f.root)).toEqual(["run.sh"]);
    await f.write("fresh");
    expect(fs.statSync(join(f.root, "fresh")).mode & 0o777).toBe(0o666 & ~process.umask());
  });

  test("a failed write leaves the old file and no staging file", async () => {
    const f = await fixture();
    fs.writeFileSync(join(f.root, "file"), "old");
    spies.push(spyOn(writeNative(), "renameAt").mockImplementation(() => { throw new Error("disk"); }));
    expect(await code(f.write("file"))).not.toBe("ok");
    expect(inside(f.root)).toEqual(["file"]);
    expect(fs.readFileSync(join(f.root, "file"), "utf8")).toBe("old");
  });

  test("C3/M6: a file no one may write is refused, not replaced", async () => {
    const f = await fixture(), file = join(f.root, "locked");
    fs.writeFileSync(file, "old");
    fs.chmodSync(file, 0o444);
    expect(await code(f.write("locked"))).toBe("capability_denied");
    expect(fs.readFileSync(file, "utf8")).toBe("old");
    expect(fs.statSync(file).mode & 0o777).toBe(0o444);
    expect(inside(f.root)).toEqual(["locked"]);
  });

  test("C3/M7: a full disk is reported as a full disk, not as a link", async () => {
    const f = await fixture(), native = writeNative(), real = native.openAt;
    spies.push(spyOn(native, "openAt").mockImplementation((...args: Parameters<typeof real>) => {
      if (String(args[1]).startsWith(".pacer-write-")) throw new NativeWriteError(osConstants.errno.ENOSPC);
      return real.apply(native, args);
    }));
    await expect(f.write("file")).rejects.toMatchObject({ code: "plugin_unavailable", message: expect.stringContaining("ENOSPC") });
  });

  test("C3/M5: when removing the staged file fails too, the write's own error is reported", async () => {
    const f = await fixture();
    spies.push(spyOn(writeNative(), "renameAt").mockImplementation(() => { throw new NativeWriteError(osConstants.errno.EROFS); }));
    spies.push(spyOn(writeNative(), "unlinkAt").mockImplementation(() => { throw new NativeWriteError(osConstants.errno.EPERM); }));
    await expect(f.write("file")).rejects.toMatchObject({ code: "plugin_unavailable", message: expect.stringContaining("EROFS") });
  });
});

test("a read tree refuses every write and creates nothing", async () => {
  const f = await fixture("read");
  fs.writeFileSync(join(f.root, "file"), "old");
  expect(Buffer.from((await f.read("file")).base64, "base64").toString()).toBe("old");
  for (const path of ["file", "new", "dir/new"]) expect(await code(f.write(path))).toBe("capability_denied");
  expect(inside(f.root)).toEqual(["file"]);
  expect(fs.readFileSync(join(f.root, "file"), "utf8")).toBe("old");
});

describe("a path cannot leave the tree", () => {
  test("through ..", async () => {
    const f = await fixture();
    fs.mkdirSync(join(f.root, "a"));
    for (const path of ["..", "../outside/secret", "a/../../outside/secret", "a/..", "./a", "a//b", "a/"]) await refusedEverywhere(f, path);
  });

  test("as an absolute path, even one inside it", async () => {
    const f = await fixture();
    fs.writeFileSync(join(f.root, "file"), "x");
    for (const path of [join(f.outside, "secret"), join(f.root, "file"), "/"]) await refusedEverywhere(f, path);
  });

  test("with a NUL byte or broken text", async () => {
    const f = await fixture();
    for (const path of ["a\0b", "a\ud800"]) await refusedEverywhere(f, path, "invalid_input");
  });

  test("through a linked file", async () => {
    const f = await fixture();
    fs.writeFileSync(join(f.root, "real"), "x");
    fs.symlinkSync(join(f.outside, "secret"), join(f.root, "out"));
    fs.symlinkSync("real", join(f.root, "in"));
    fs.symlinkSync(join(f.outside, "missing"), join(f.root, "dangling"));
    for (const path of ["out", "in", "dangling"]) await refusedEverywhere(f, path);
    expect(inside(f.outside)).toEqual(["secret"]);
    expect(fs.readFileSync(join(f.outside, "secret"), "utf8")).toBe("secret");
  });

  test("through a linked directory", async () => {
    const f = await fixture();
    fs.symlinkSync(f.outside, join(f.root, "dir"));
    for (const path of ["dir/secret", "dir/new/deep"]) await refusedEverywhere(f, path);
    expect(await code(f.list("dir"))).toBe("capability_denied");
    expect(inside(f.outside)).toEqual(["secret"]);
  });

  test("through a parent swapped for a link just before it is opened", async () => {
    for (const action of ["read", "write", "list"] as const) {
      const f = await fixture();
      fs.mkdirSync(join(f.root, "dir"));
      fs.writeFileSync(join(f.root, "dir", "secret"), "mine");
      const swapped = atOpen("dir", "before", () => { fs.renameSync(join(f.root, "dir"), join(f.root, "moved")); fs.symlinkSync(f.outside, join(f.root, "dir")); });
      expect([action, await code(f[action](action === "list" ? "dir" : "dir/secret"))]).toEqual([action, "capability_denied"]);
      expect(swapped()).toBe(true);
      expect(fs.readFileSync(join(f.outside, "secret"), "utf8")).toBe("secret");
      for (const spy of spies.splice(0)) spy.mockRestore();
    }
  });

  test("a read whose parent is swapped after it is opened reads the file that was inside", async () => {
    const f = await fixture();
    fs.mkdirSync(join(f.root, "dir"));
    fs.writeFileSync(join(f.root, "dir", "secret"), "mine");
    const swapped = atOpen("dir", "after", () => { fs.renameSync(join(f.root, "dir"), join(f.root, "moved")); fs.symlinkSync(f.outside, join(f.root, "dir")); });
    expect(Buffer.from((await f.read("dir/secret")).base64, "base64").toString()).toBe("mine");
    expect(swapped()).toBe(true);
  });

  test("a write whose parent is swapped while it is staged changes nothing", async () => {
    const f = await fixture();
    fs.mkdirSync(join(f.root, "dir"));
    const swapped = atOpen(".pacer-write-*", "after", () => { fs.renameSync(join(f.root, "dir"), join(f.root, "moved")); fs.symlinkSync(f.outside, join(f.root, "dir")); });
    expect(await code(f.write("dir/secret"))).toBe("capability_denied");
    expect(swapped()).toBe(true);
    expect(fs.readFileSync(join(f.outside, "secret"), "utf8")).toBe("secret");
    expect(inside(join(f.root, "moved"))).toEqual([]);
  });

  test("a write whose parent is replaced by another directory while it is staged is a conflict", async () => {
    const f = await fixture();
    fs.mkdirSync(join(f.root, "dir"));
    atOpen(".pacer-write-*", "after", () => { fs.renameSync(join(f.root, "dir"), join(f.outside, "moved")); fs.mkdirSync(join(f.root, "dir")); });
    expect(await code(f.write("dir/file"))).toBe("conflict");
    expect(inside(join(f.outside, "moved"))).toEqual([]);
    expect(inside(join(f.root, "dir"))).toEqual([]);
  });

  test("when its root is swapped after the call started", async () => {
    const f = await fixture();
    fs.writeFileSync(join(f.root, "secret"), "mine");
    fs.renameSync(f.root, join(f.top, "moved"));
    await refusedEverywhere(f, "secret");
    fs.symlinkSync(f.outside, f.root);
    await refusedEverywhere(f, "secret");
    expect(fs.readFileSync(join(f.outside, "secret"), "utf8")).toBe("secret");
  });

  test("when its root is swapped between the grant and the call", () => {
    const f = base(), resources = withTrees(f.ctx, [{ name: "t", root: f.root, mode: "read" }])!;
    fs.renameSync(f.root, join(f.top, "moved"));
    fs.symlinkSync(f.outside, f.root);
    const owner = createCallAuthority(f.ctx, resources, { grants: ["fs.tree"], deadlineMs: Date.now() + 60_000 });
    owners.push(owner);
    expect(() => prepareTreeAuthority(owner)).toThrow(/granted directory/);
  });
});

describe("files that are not the tree's own plain content", () => {
  test("a hard link is neither read nor replaced", async () => {
    const f = await fixture();
    fs.linkSync(join(f.outside, "secret"), join(f.root, "hard"));
    expect(await code(f.read("hard"))).toBe("capability_denied");
    expect(await code(f.write("hard"))).toBe("capability_denied");
    expect(fs.readFileSync(join(f.outside, "secret"), "utf8")).toBe("secret");
    expect(fs.readFileSync(join(f.root, "hard"), "utf8")).toBe("secret");
  });

  test("a hard link removed while it is checked is not read", async () => {
    const f = await fixture(), hard = join(f.root, "hard");
    fs.linkSync(join(f.outside, "secret"), hard);
    const removed = atOpen("hard", "after", () => fs.unlinkSync(hard));
    expect(await code(f.read("hard"))).not.toBe("ok");
    expect(removed()).toBe(true);
  });

  test("a hard link replaced by another file while it is checked is not read", async () => {
    const f = await fixture(), hard = join(f.root, "hard");
    fs.linkSync(join(f.outside, "secret"), hard);
    atOpen("hard", "after", () => { fs.unlinkSync(hard); fs.writeFileSync(hard, "mine"); });
    expect(await code(f.read("hard"))).not.toBe("ok");
  });

  test("a hard link that passed the check once is checked again after the read", async () => {
    const f = await fixture(), hard = join(f.root, "hard"), native = writeNative(), real = native.statAt;
    fs.linkSync(join(f.outside, "secret"), hard);
    let lookups = 0;
    // The link is removed inside the first lookup, which then shows one link.
    spies.push(spyOn(native, "statAt").mockImplementation((fd, name) => {
      const stat = real.call(native, fd, name);
      if (lookups++) return stat;
      return { ...stat, links: 1 };
    }));
    const fstat = fs.fstatSync;
    spies.push(spyOn(fs, "fstatSync").mockImplementation(((fd: number) => {
      const stat = fstat(fd);
      if (stat.isFile()) stat.nlink = 1;
      return stat;
    }) as never));
    expect(await code(f.read("hard"))).not.toBe("ok");
    expect(lookups).toBe(2);
  });

  test("the name lookup agrees with the file system", async () => {
    const f = await fixture(), native = writeNative(), fd = fs.openSync(f.root, "r");
    try {
      fs.writeFileSync(join(f.root, "file"), "x");
      const { ino } = fs.lstatSync(join(f.root, "file"), { bigint: true });
      expect(native.statAt(fd, "file")).toEqual({ ino, links: 1 });
      fs.linkSync(join(f.root, "file"), join(f.root, "again"));
      expect(native.statAt(fd, "file")).toEqual({ ino, links: 2 });
      fs.symlinkSync("file", join(f.root, "link"));
      expect(native.statAt(fd, "link").ino).toBe(fs.lstatSync(join(f.root, "link"), { bigint: true }).ino);
      expect(() => native.statAt(fd, "missing")).toThrow();
    } finally { fs.closeSync(fd); }
  });

  test("a fifo is refused at once and listed without being opened", async () => {
    const f = await fixture();
    expect(Bun.spawnSync(["mkfifo", join(f.root, "pipe")]).exitCode).toBe(0);
    const started = performance.now();
    await refusedEverywhere(f, "pipe");
    expect((await f.list()).entries).toEqual([{ name: "pipe", kind: "other" }]);
    expect(performance.now() - started).toBeLessThan(2000);
  }, 10_000);

  test("a socket is refused", async () => {
    const f = await fixture();
    // Bound by a short relative path: an absolute one is over the limit of a socket address.
    const server = createServer(), cwd = process.cwd();
    try {
      process.chdir(f.root);
      await new Promise<void>((done, fail) => server.once("error", fail).listen("sock", done));
    } finally { process.chdir(cwd); }
    expect(fs.lstatSync(join(f.root, "sock")).isSocket()).toBe(true);
    await refusedEverywhere(f, "sock");
    await new Promise(done => server.close(done));
  });

  test("a device is refused", () => {
    // Nothing on this machine may make a device node, so a granted root of them stands in.
    const f = base();
    const owner = issue(f.ctx, [{ name: "dev", root: "/dev", mode: "read" }]);
    return ask(f.ctx, owner, "roots", {}).then(async ({ trees: [{ tree }] }) =>
      expect(await code(ask(f.ctx, owner, "read", { tree, path: "null" }))).toBe("capability_denied"));
  });

  test("what is on another volume is refused", async () => {
    const f = await fixture();
    fs.writeFileSync(join(f.root, "file"), "x");
    const ino = fs.statSync(join(f.root, "file")).ino, real = fs.fstatSync;
    spies.push(spyOn(fs, "fstatSync").mockImplementation(((fd: number) => {
      const stat = real(fd);
      if (stat.ino === ino) stat.dev += 1;
      return stat;
    }) as never));
    expect(await code(f.read("file"))).toBe("capability_denied");
  });

  test("a directory is not read or replaced as a file", async () => {
    const f = await fixture();
    fs.mkdirSync(join(f.root, "dir"));
    expect(await code(f.read("dir"))).toBe("capability_denied");
    expect(await code(f.write("dir"))).toBe("capability_denied");
  });
});

describe(".git", () => {
  test("is never listed, read or written, as a directory or a file, at any depth", async () => {
    const f = await fixture();
    for (const at of ["", "sub/", "sub/deep/"]) {
      fs.mkdirSync(join(f.root, at, ".git"), { recursive: true });
      fs.writeFileSync(join(f.root, at, ".git", "config"), "config");
      for (const path of [`${at}.git`, `${at}.git/config`, `${at}.git/hooks/new`]) await refusedEverywhere(f, path);
      expect((await f.list(at.slice(0, -1))).entries.map((e: any) => e.name)).not.toContain(".git");
      fs.rmSync(join(f.root, at, ".git"), { recursive: true });
      fs.writeFileSync(join(f.root, at, ".git"), "gitdir: elsewhere");
      await refusedEverywhere(f, `${at}.git`);
      expect((await f.list(at.slice(0, -1))).entries.map((e: any) => e.name)).not.toContain(".git");
      expect(fs.readFileSync(join(f.root, at, ".git"), "utf8")).toBe("gitdir: elsewhere");
      fs.rmSync(join(f.root, at, ".git"));
      fs.mkdirSync(join(f.root, "sub", "deep"), { recursive: true });
    }
  });

  const aliases = [".GIT", ".Git", ".gIt", ".g\u200cit", ".git\u200d", "\ufeff.git", ".git.", ".git ", "git~1", "GIT~2", "\uff0egit"];
  test("is refused in every spelling a file system could take for it, whether it exists or not", async () => {
    for (const name of [...aliases, ".hg", ".svn", ".jj"]) expect([name, isVcsName(name)]).toEqual([name, true]);
    for (const name of [".gitignore", ".github", "git", ".gitmodules", "x.git", "git~x"]) expect([name, isVcsName(name)]).toEqual([name, false]);
    const f = await fixture();
    for (const name of aliases) await refusedEverywhere(f, `${name}/hooks/post-checkout`);
    expect(inside(f.root)).toEqual([]);
    fs.mkdirSync(join(f.root, ".git"));
    for (const name of aliases) await refusedEverywhere(f, `${name}/config`);
    expect(inside(join(f.root, ".git"))).toEqual([]);
  });

  test("is refused by identity under a spelling the name rule does not know", async () => {
    const f = await fixture();
    fs.mkdirSync(join(f.root, ".git"));
    fs.writeFileSync(join(f.root, ".git", "config"), "config");
    // Stands in for a file system that takes `alias` for `.git`.
    const native = writeNative(), real = native.openAt;
    spies.push(spyOn(native, "openAt").mockImplementation((fd, name, ...rest) => real.call(native, fd, name === "alias" ? ".git" : name, ...rest)));
    await refusedEverywhere(f, "alias/config");
  });
});

describe("limits", () => {
  test("path length and depth", async () => {
    const f = await fixture();
    const deep = Array(TREE_DEPTH_MAX).fill("d").join("/");
    expect(await code(f.write(deep))).toBe("ok");
    await refusedEverywhere(f, `${deep}/d`, "invalid_input");
    const long = Array(6).fill("x".repeat(169)).join("/");
    expect(Buffer.byteLength(long)).toBeLessThanOrEqual(TREE_PATH_MAX_BYTES);
    expect(await code(f.read(long))).toBe("not_found");
    // Under the schema's character limit, over the byte limit.
    const wide = Array(6).fill("é".repeat(100)).join("/");
    expect(wide.length).toBeLessThan(TREE_PATH_MAX_BYTES);
    await refusedEverywhere(f, wide, "invalid_input");
    await refusedEverywhere(f, "x".repeat(TREE_PATH_MAX_BYTES + 1), "invalid_input");
  });

  test("bytes per read", async () => {
    const f = await fixture(), size = TREE_READ_MAX_BYTES + 10;
    fs.writeFileSync(join(f.root, "big"), Buffer.alloc(size, 7));
    const first = await f.read("big");
    expect(Buffer.from(first.base64, "base64").length).toBe(TREE_READ_MAX_BYTES);
    expect(first.size).toBe(size);
    expect(Buffer.from((await f.call("read", { path: "big", offset: TREE_READ_MAX_BYTES })).base64, "base64").length).toBe(10);
    expect((await f.call("read", { path: "big", offset: size + 5 })).base64).toBe("");
    expect(await code(f.call("read", { path: "big", length: TREE_READ_MAX_BYTES + 1 }))).toBe("invalid_input");
    expect(Buffer.byteLength(JSON.stringify(first))).toBeLessThan(MAX_LINE_BYTES / 2);
  });

  test("bytes per write", async () => {
    const f = await fixture();
    const base64 = (size: number) => Buffer.alloc(size, 1).toString("base64");
    expect(await f.call("write", { path: "max", base64: base64(TREE_WRITE_MAX_BYTES) })).toEqual({ bytes: TREE_WRITE_MAX_BYTES });
    for (const size of [TREE_WRITE_MAX_BYTES + 1, TREE_WRITE_MAX_BYTES + 3000])
      expect(await code(f.call("write", { path: "over", base64: base64(size) }))).toMatch(/^(too_large|invalid_input)$/);
    for (const text of ["a", "@@@@", "YWI", "YWJ="]) expect(await code(f.call("write", { path: "bad", base64: text }))).toBe("invalid_input");
    expect(inside(f.root)).toEqual(["max"]);
    const request = { jsonrpc: "2.0", id: Number.MAX_SAFE_INTEGER, method: "capability.fs.tree.write", params: { tree: f.tree, path: "\u0001".repeat(TREE_PATH_MAX_BYTES), base64: base64(TREE_WRITE_MAX_BYTES) } };
    expect(CAPABILITY_METHODS["capability.fs.tree.write"]!.params.safeParse(request.params).success).toBe(true);
    expect(Buffer.byteLength(JSON.stringify(request))).toBeLessThan(MAX_LINE_BYTES);
  });

  test("entries per list, with every name reached through the pages", async () => {
    const f = await fixture(), names = Array.from({ length: TREE_LIST_MAX + 25 }, (_, i) => `f${String(i).padStart(4, "0")}`);
    for (const name of names) fs.writeFileSync(join(f.root, name), "");
    const first = await f.list();
    expect(first.entries).toHaveLength(TREE_LIST_MAX);
    expect(first.next).toBe(names[TREE_LIST_MAX - 1]);
    const second = await f.call("list", { after: first.next });
    expect([...first.entries, ...second.entries].map((e: any) => e.name)).toEqual(names);
    expect(second.next).toBeUndefined();
    expect((await f.call("list", { limit: 3 })).entries).toHaveLength(3);
    expect(await code(f.call("list", { limit: TREE_LIST_MAX + 1 }))).toBe("invalid_input");
  });

  test("a page of the widest names fits one line", async () => {
    const f = await fixture();
    // Each control character takes six bytes of JSON.
    for (let i = 0; i < TREE_LIST_MAX; i++) fs.writeFileSync(join(f.root, "\u0001".repeat(250) + String(i).padStart(4, "0")), "");
    let after: string | undefined, count = 0;
    do {
      const page = await f.call("list", after === undefined ? {} : { after });
      expect(Buffer.byteLength(JSON.stringify(page))).toBeLessThan(TREE_LIST_MAX_BYTES + 4096);
      expect(page.entries.length).toBeGreaterThan(0);
      count += page.entries.length;
      after = page.next;
    } while (after !== undefined);
    expect(count).toBe(TREE_LIST_MAX);
  });

  test("a directory with too many entries is an error, not a short list", async () => {
    const f = await fixture();
    spies.push(spyOn(writeNative(), "dirents").mockImplementation(function* () { for (let i = 0; i <= TREE_SCAN_MAX; i++) yield { name: Buffer.from(`f${i}`), type: 8 }; }));
    expect(await code(f.list())).toBe("too_large");
  });

  test("a name that is not UTF-8 is counted", async () => {
    const f = await fixture();
    spies.push(spyOn(writeNative(), "dirents").mockImplementation(function* () { yield { name: Buffer.from([0xff]), type: 8 }; }));
    expect(await f.list()).toEqual({ entries: [], skipped: 1 });
  });

  test("trees per call", () => {
    const f = base();
    const requests = Array.from({ length: CALL_TREES_MAX + 1 }, (_, i): TreeRequest => ({ name: `t${i}`, root: f.root, mode: "read" }));
    expect(withTrees(f.ctx, requests.slice(1))!.trees).toHaveLength(CALL_TREES_MAX);
    expect(() => withTrees(f.ctx, requests)).toThrow(/at most 8/);
  });

  test("a file that changes during the read is a conflict", async () => {
    const f = await fixture();
    fs.writeFileSync(join(f.root, "file"), "0123456789");
    const real = fs.read;
    spies.push(spyOn(fs, "read").mockImplementation(((...args: unknown[]) => { fs.writeFileSync(join(f.root, "file"), "0123456789 and more"); return (real as any)(...args); }) as never));
    expect(await code(f.read("file"))).toBe("conflict");
  });
});

describe("a tree belongs to one call", () => {
  test("it stops working when the call ends, and its descriptor is closed", async () => {
    const f = await fixture();
    fs.writeFileSync(join(f.root, "file"), "x");
    const opened = spyOn(fs, "closeSync");
    spies.push(opened);
    await f.owner.revoke();
    expect(opened).toHaveBeenCalledTimes(1);
    expect(await code(f.read("file"))).not.toBe("ok");
    expect(await code(ask(f.ctx, f.owner, "roots", {}))).not.toBe("ok");
    expect(await code(answerTree(f.owner, "capability.fs.tree.read", { tree: f.tree, path: "file" }))).not.toBe("ok");
  });

  test("another call's handle is refused, even for the same directory", async () => {
    const f = await fixture();
    fs.writeFileSync(join(f.root, "file"), "x");
    const other = issue(f.ctx, [{ name: "worktree", root: f.root, mode: "read-write" }]);
    const { trees } = await ask(f.ctx, other, "roots", {});
    expect(trees[0].tree).not.toBe(f.tree);
    expect(await code(ask(f.ctx, other, "read", { tree: f.tree, path: "file" }))).toBe("capability_denied");
    expect(await code(ask(f.ctx, f.owner, "read", { tree: trees[0].tree, path: "file" }))).toBe("capability_denied");
    await f.owner.revoke();
    expect(await code(ask(f.ctx, other, "read", { tree: f.tree, path: "file" }))).toBe("capability_denied");
    expect(await code(ask(f.ctx, other, "read", { tree: trees[0].tree, path: "file" }))).toBe("ok");
  });

  test("a call without trees, without the grant, or without an owning call is refused", async () => {
    const f = base();
    const none = issue(f.ctx, []), ungranted = issue(f.ctx, [{ name: "t", root: f.root, mode: "read" }], []);
    for (const owner of [none, ungranted, undefined]) for (const method of ["roots", "list", "read", "write"])
      expect(await code(ask(f.ctx, owner, method, { roots: {}, list: { tree: "x" }, read: { tree: "x", path: "a" }, write: { tree: "x", path: "a", base64: "" } }[method]))).toBe("capability_denied");
    const undeclared = { ...manifest, capabilities: [] };
    const owner = issue(f.ctx, [{ name: "t", root: f.root, mode: "read" }]);
    expect(await code(answerCapability(f.ctx, { id: "fx-tree", manifest: undeclared }, "capability.fs.tree.roots", {}, owner))).toBe("capability_denied");
  });
});

describe("granting", () => {
  const refused = (f: ReturnType<typeof base>, request: Partial<TreeRequest>) =>
    expect(() => withTrees(f.ctx, [{ name: "t", root: f.root, mode: "read", ...request }])).toThrow(/cannot grant|absolute|relative|version-control|tree name/);

  type Task = Parameters<typeof callerTrees>[2];
  const executor = { kind: "executor", taskId: "t1", workdir: "/somewhere/else" } as Parameters<typeof callerTrees>[1];
  const task = (record: object) => ({ id: "t1", ...record }) as Task;
  const granted = (f: ReturnType<typeof base>, record: object) => withTrees(f.ctx, callerTrees(f.ctx, executor, task(record)))?.trees;

  test("only an executor brings a directory", () => {
    const f = base();
    for (const kind of ["user", "planner"]) expect(callerTrees(f.ctx, { kind } as Parameters<typeof callerTrees>[1], task({ worktree: f.root }))).toEqual([]);
    expect(withTrees(f.ctx, [])).toBeUndefined();
    expect(granted(f, {})).toBeUndefined();
    expect(() => callerTrees(f.ctx, executor, task({ id: "t2", worktree: f.root }))).toThrow(/another task/);
    expect(() => callerTrees(f.ctx, executor, undefined)).toThrow(/another task/);
  });

  test("an executor in its own worktree brings the whole worktree, whatever folder of it was recorded", () => {
    const f = base(), top = join(f.ctx.pacerHome, "worktrees", "repo-1", "t1");
    fs.mkdirSync(join(top, "packages", "app"), { recursive: true });
    for (const worktree of [top, join(top, "packages", "app")])
      expect(granted(f, { worktree })).toMatchObject([{ name: "worktree", path: top, mode: "read-write" }]);
    expect(granted(f, { run: { workdir: top } })).toMatchObject([{ path: top }]);
    // The executor replaces a folder of it.
    fs.renameSync(join(top, "packages"), join(top, "moved"));
    fs.mkdirSync(join(f.outside, "app"));
    fs.symlinkSync(f.outside, join(top, "packages"));
    expect(granted(f, { worktree: join(top, "packages", "app") })).toMatchObject([{ path: top }]);
    // Or the worktree, or the folder above it.
    for (const replaced of [top, dirname(top)]) {
      fs.renameSync(replaced, `${replaced}-moved`);
      fs.symlinkSync(f.outside, replaced);
      fs.mkdirSync(join(f.outside, "t1"), { recursive: true });
      expect(() => granted(f, { worktree: top })).toThrow(/cannot grant/);
      fs.unlinkSync(replaced);
      fs.renameSync(`${replaced}-moved`, replaced);
    }
    expect(() => granted(f, { worktree: join(f.ctx.pacerHome, "worktrees", "repo-1") })).toThrow(/cannot grant/);
  });

  test("an executor in the user's checkout brings the folder it works in, unless a link now leads there", () => {
    const f = base(), workdir = join(f.root, "packages", "app");
    fs.mkdirSync(workdir, { recursive: true });
    expect(granted(f, { worktree: workdir })).toMatchObject([{ path: workdir, mode: "read-write" }]);
    fs.renameSync(join(f.root, "packages"), join(f.root, "moved"));
    fs.mkdirSync(join(f.outside, "app"));
    fs.symlinkSync(f.outside, join(f.root, "packages"));
    expect(() => granted(f, { worktree: workdir })).toThrow(/cannot grant/);
  });

  test("a task on another machine is refused, even if the path exists here", () => {
    const f = base();
    for (const record of [{ worktree: `box:${f.root}` }, { worktree: f.root, run: { host: "box", workdir: f.root } }, { worktree: f.root, run: { remoteWorktree: f.root } },
      { worktree: f.root, runClaim: { host: "box" } }, { worktree: f.root, remotePrepareIntent: {} }, { run: { workdir: `box:${f.root}` } }])
      expect(() => granted(f, record)).toThrow(/another machine/);
  });

  test("a root swapped for a link while it is checked is refused", () => {
    for (const at of [f => f.root, f => dirname(f.root)] as ((f: { root: string }) => string)[]) {
      const f = base();
      f.root = join(f.top, "mid", "tree");
      fs.mkdirSync(f.root, { recursive: true });
      fs.mkdirSync(join(f.outside, "tree"));
      const swapped = at(f), real = fs.lstatSync;
      let done = false;
      const spy = spyOn(fs, "lstatSync").mockImplementation(((path: string, ...rest: []) => {
        const stat = real(path, ...rest);
        if (!done && path === f.root) { done = true; fs.renameSync(swapped, `${swapped}-moved`); fs.symlinkSync(swapped === f.root ? join(f.outside, "tree") : f.outside, swapped); }
        return stat;
      }) as never);
      expect(() => withTrees(f.ctx, [{ name: "t", root: f.root, mode: "read" }])).toThrow(/cannot grant/);
      spy.mockRestore();
      expect(done).toBe(true);
    }
  });

  test("a link above the root is refused", () => {
    const f = base();
    fs.mkdirSync(join(f.outside, "tree"));
    fs.symlinkSync(f.outside, join(f.top, "above"));
    refused(f, { root: join(f.top, "above", "tree") });
  });

  test("a tree made by hand passes the same checks", () => {
    const f = base();
    fs.mkdirSync(join(f.ctx.pacerHome, "secrets"));
    fs.mkdirSync(join(f.root, ".git"));
    for (const path of [f.home, f.top, f.ctx.pacerHome, join(f.ctx.pacerHome, "secrets"), join(f.root, ".git")]) {
      const { dev, ino } = fs.statSync(path);
      const owner = createCallAuthority(f.ctx, { reads: [], commands: [], stores: [], trees: [{ name: "t", path, mode: "read", identity: { dev, ino } }] },
        { grants: ["fs.tree"], deadlineMs: Date.now() + 60_000 });
      owners.push(owner);
      expect(() => prepareTreeAuthority(owner)).toThrow(/cannot grant/);
    }
  });

  test("nothing is granted when a home cannot be resolved, unless it does not exist", () => {
    for (const which of ["home", "pacerHome"] as const) {
      const f = base(), real = fs.realpathSync.native;
      const spy = spyOn(fs.realpathSync, "native").mockImplementation(((path: string) => {
        if (path === f.ctx[which]) throw Object.assign(new Error("denied"), { code: "EACCES" });
        return real(path);
      }) as never);
      refused(f, {});
      spy.mockRestore();
    }
    const f = base();
    expect(withTrees({ home: join(f.home, "gone"), pacerHome: join(f.home, "gone", ".pacer") }, [{ name: "t", root: f.root, mode: "read" }])!.trees).toHaveLength(1);
  });

  test("never the home, pacer's home or anything above them", () => {
    const f = base();
    for (const root of [f.home, f.top, "/", f.ctx.pacerHome, dirname(f.top)]) refused(f, { root });
  });

  test("inside pacer's home, only a task's worktree", () => {
    const f = base(), worktrees = join(f.ctx.pacerHome, "worktrees");
    fs.mkdirSync(join(worktrees, "repo", "task", "src"), { recursive: true });
    fs.mkdirSync(join(f.ctx.pacerHome, "secrets", "x"), { recursive: true });
    for (const root of [worktrees, join(worktrees, "repo"), join(f.ctx.pacerHome, "secrets", "x")]) refused(f, { root });
    for (const root of [join(worktrees, "repo", "task"), join(worktrees, "repo", "task", "src")])
      expect(withTrees(f.ctx, [{ name: "t", root, mode: "read-write" }])!.trees![0]!.path).toBe(root);
  });

  test("never version-control data, a link, a file or a missing or relative path", () => {
    const f = base();
    fs.mkdirSync(join(f.root, ".git", "hooks"), { recursive: true });
    fs.symlinkSync(f.outside, join(f.top, "link"));
    for (const root of [join(f.root, ".git"), join(f.root, ".git", "hooks"), join(f.top, "link"), `${join(f.top, "link")}/`, join(f.outside, "secret"), join(f.top, "missing"), "tree"]) refused(f, { root });
    refused(f, { name: "Bad Name" });
  });

  test("a chosen path below the root never follows a link or leaves it", () => {
    const f = base();
    fs.mkdirSync(join(f.root, "design", "canvas"), { recursive: true });
    fs.symlinkSync(f.outside, join(f.root, "linked"));
    expect(withTrees(f.ctx, [{ name: "t", root: f.root, path: "design/canvas", mode: "read" }])!.trees![0]!.path).toBe(join(f.root, "design", "canvas"));
    for (const path of ["linked", "linked/x", "../outside", f.outside, ".git", "missing"]) refused(f, { path });
  });
});

test("Intel Macs use the 64-bit inode calls, which are the plain ones elsewhere", () => {
  expect(libcNames("darwin", "x64")).toEqual({ fdopendir: "fdopendir$INODE64", readdir: "readdir$INODE64", stat: "fstatat$INODE64" });
  for (const [platform, arch] of [["darwin", "arm64"], ["linux", "x64"], ["linux", "arm64"]] as const)
    expect(libcNames(platform, arch)).toEqual({ fdopendir: "fdopendir", readdir: "readdir", stat: platform === "darwin" ? "fstatat" : "statx" });
});

test("the SDK reads a file in pieces and notices one that changes between them", async () => {
  const f = await fixture();
  const trees = createTrees((method, params) => answerCapability(f.ctx, { id: "fx-tree", manifest }, method, params, f.owner) as Promise<any>);
  const [root] = await trees.roots();
  const bytes = Buffer.alloc(TREE_READ_MAX_BYTES + 100, 5);
  fs.writeFileSync(join(f.root, "big"), bytes);
  expect(Buffer.from(await trees.read(root!.tree, "big")).equals(bytes)).toBe(true);
  expect((await trees.read(root!.tree, "big", bytes.length)).length).toBe(bytes.length);
  await expect(trees.read(root!.tree, "big", 10)).rejects.toThrow(/over 10 bytes/);
  await trees.write(root!.tree, "small", "text");
  expect(Buffer.from(await trees.read(root!.tree, "small")).toString()).toBe("text");
  await expect(trees.write(root!.tree, "x", new Uint8Array(TREE_WRITE_MAX_BYTES + 1))).rejects.toThrow(/512 KiB/);
  expect((await trees.list(root!.tree)).entries.map(e => e.name)).toEqual(["big", "small"]);
  let size = 600_000;
  const changing = createTrees((async () => ({ base64: Buffer.alloc(256 * 1024).toString("base64"), size: size++, mtimeMs: 1 })) as never);
  await expect(changing.read("t", "x")).rejects.toThrow(/changed/);
});
