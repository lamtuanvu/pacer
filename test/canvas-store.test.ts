import { expect, test } from "bun:test";
import { readdirSync, statSync } from "node:fs";
import { join } from "node:path";
import { createHash } from "node:crypto";
import { fakeCtx } from "./helpers";
import {
  bumpProject, closeProject, getProject, listProjects, listRevisions, listViews, newProjectId,
  openProject, readBlob, recordRevision, upsertView,
} from "../src/canvas/store";

const input = (root = "/proj/a") => ({ root, repo: null, relPath: null, name: "A" });
const bytes = (s: string) => new TextEncoder().encode(s);

test("project ids are cnv_ plus ten base32 characters", () => {
  expect(newProjectId()).toMatch(/^cnv_[a-z2-7]{10}$/);
});

test("opening the same root twice returns the same project", () => {
  const ctx = fakeCtx();
  const a = openProject(ctx, input());
  const b = openProject(ctx, input());
  expect(b.id).toBe(a.id);
  expect(b.token).toBe(a.token);
  expect(listProjects(ctx)).toHaveLength(1);
  expect(getProject(ctx, a.id)?.rev).toBe(0);
});

test("token is 64 lowercase hex and changes after close and reopen, id stays", () => {
  const ctx = fakeCtx();
  const a = openProject(ctx, input());
  expect(a.token).toMatch(/^[0-9a-f]{64}$/);
  closeProject(ctx, a.id);
  const b = openProject(ctx, input());
  expect(b.id).toBe(a.id);
  expect(b.token).toMatch(/^[0-9a-f]{64}$/);
  expect(b.token).not.toBe(a.token);
});

test("bumpProject increments rev, applies indexError, and refuses a stale rev", () => {
  const ctx = fakeCtx();
  const p = openProject(ctx, input());
  expect(bumpProject(ctx, p.id, 0).rev).toBe(1);
  expect(bumpProject(ctx, p.id, undefined, { indexError: "bad" })).toMatchObject({ rev: 2, indexError: "bad" });
  expect(bumpProject(ctx, p.id, 2, { indexError: null }).indexError).toBeNull();
  try {
    bumpProject(ctx, p.id, 0);
    throw new Error("expected conflict");
  } catch (e) {
    expect((e as { code?: string }).code).toBe("conflict");
  }
});

test("views are upserted and dropped on close", () => {
  const ctx = fakeCtx();
  const p = openProject(ctx, input());
  upsertView(ctx, { projectId: p.id, view: "base", root: "/proj/a", taskId: null, state: "ok" });
  upsertView(ctx, { projectId: p.id, view: "base", root: "/proj/a", taskId: null, state: "missing" });
  expect(listViews(ctx, p.id)).toEqual([{ projectId: p.id, view: "base", root: "/proj/a", taskId: null, state: "missing", indexError: null }]);
  closeProject(ctx, p.id);
  expect(listViews(ctx, p.id)).toEqual([]);
});

test("identical bytes store one revision and one 0600 blob; close keeps revisions", () => {
  const ctx = fakeCtx();
  const p = openProject(ctx, input());
  const data = bytes("<html>x</html>");
  const hash = createHash("sha256").update(data).digest("hex");
  const row = { projectId: p.id, view: "base", file: "a.html", hash, author: "human", at: 1 };
  expect(recordRevision(ctx, row, data)).toBe(true);
  expect(recordRevision(ctx, { ...row, at: 2 }, data)).toBe(false);
  expect(listRevisions(ctx, p.id, "a.html")).toHaveLength(1);
  const blobs = join(ctx.pacerHome, "canvas", "blobs");
  const dir = join(blobs, hash.slice(0, 2));
  expect(readdirSync(dir)).toEqual([hash]);
  expect(statSync(join(dir, hash)).mode & 0o777).toBe(0o600);
  expect(statSync(dir).mode & 0o777).toBe(0o700);
  expect(recordRevision(ctx, { ...row, at: 3, hash: createHash("sha256").update(bytes("y")).digest("hex") }, bytes("y"))).toBe(true);
  closeProject(ctx, p.id);
  expect(listRevisions(ctx, p.id, "a.html")).toHaveLength(2);
  expect(Buffer.from(readBlob(ctx, hash)!).toString()).toBe("<html>x</html>");
  expect(readBlob(ctx, "0".repeat(64))).toBeNull();
});

test("listRevisions filters by view and recordRevision rejects a hash that does not match the bytes", () => {
  const ctx = fakeCtx();
  const p = openProject(ctx, input());
  const h = (s: string) => createHash("sha256").update(bytes(s)).digest("hex");
  recordRevision(ctx, { projectId: p.id, view: "base", file: "a.html", hash: h("1"), author: "a", at: 1 }, bytes("1"));
  recordRevision(ctx, { projectId: p.id, view: "task:t1", file: "a.html", hash: h("2"), author: "a", at: 2 }, bytes("2"));
  expect(listRevisions(ctx, p.id, "a.html")).toHaveLength(2);
  expect(listRevisions(ctx, p.id, "a.html", "task:t1")).toHaveLength(1);
  expect(() => recordRevision(ctx, { projectId: p.id, view: "base", file: "a.html", hash: h("nope"), author: "a", at: 3 }, bytes("2"))).toThrow();
  expect(readBlob(ctx, "../etc")).toBeNull();
});
