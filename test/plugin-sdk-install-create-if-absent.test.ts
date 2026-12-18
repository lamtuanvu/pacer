import { expect, test } from "bun:test";
import { InstallPlan, type PlanIO } from "../packages/plugin-sdk/src/install/plan";
import { sha256 } from "../packages/plugin-sdk/src/install/helpers";
import type { PlannerRecord } from "../packages/plugin-sdk/src/install/undo";

const now = 1700000000;
function memory(initial: Record<string, { text: string; mode: number }> = {}, prior?: PlannerRecord) {
  const files = new Map(Object.entries(initial));
  const io: PlanIO = { read: async path => files.get(path) ?? null };
  return { files, plan: new InstallPlan(io, { now, pacerArgv: ["pacer"] }, "codex", prior) };
}
const owned = (path: string, text: string): PlannerRecord => ({
  planner: "codex", installedAt: 1, pacerArgv: ["pacer"], commands: [], notes: [],
  files: [{ path, action: "created", exact: true, undo: [], afterHash: sha256(text) }],
});

test("createIfAbsent writes a missing file and records it as created", async () => {
  const f = memory();
  expect(await f.plan.createIfAbsent("/skills/a/SKILL.md", "body\n")).toBe("created");
  expect(f.plan.pending.get("/skills/a/SKILL.md")).toMatchObject({ before: null, after: "body\n" });
  expect(f.plan.record.files).toMatchObject([{ path: "/skills/a/SKILL.md", action: "created", exact: true, undo: [], afterHash: sha256("body\n") }]);
  expect(f.plan.touched).toEqual(["/skills/a/SKILL.md"]);
});

test("createIfAbsent keeps a file pacer does not own: no record, no write, no backup, a note that says kept", async () => {
  const f = memory({ "/skills/a/SKILL.md": { text: "mine\n", mode: 0o600 } });
  expect(await f.plan.createIfAbsent("/skills/a/SKILL.md", "body\n")).toBe("kept");
  expect(f.plan.pending.size).toBe(0);
  expect(f.plan.record.files).toEqual([]);
  expect(f.plan.touched).toEqual([]);
  expect(f.plan.notes).toHaveLength(1);
  expect(f.plan.notes[0]).toContain("kept");
  expect(f.plan.notes[0]).toContain("/skills/a/SKILL.md");
  // Identical content is still not pacer's: nothing is claimed.
  const same = memory({ "/s": { text: "body\n", mode: 0o600 } });
  expect(await same.plan.createIfAbsent("/s", "body\n")).toBe("kept");
  expect(same.plan.record.files).toEqual([]);
});

test("createIfAbsent updates a file pacer owns and the person has not edited, and is idempotent", async () => {
  const path = "/skills/a/SKILL.md";
  const f = memory({ [path]: { text: "v1\n", mode: 0o600 } }, owned(path, "v1\n"));
  expect(await f.plan.createIfAbsent(path, "v1\n")).toBe("unchanged");
  expect(f.plan.touched).toEqual([]);
  const g = memory({ [path]: { text: "v1\n", mode: 0o600 } }, owned(path, "v1\n"));
  expect(await g.plan.createIfAbsent(path, "v2\n")).toBe("updated");
  expect(g.plan.pending.get(path)).toMatchObject({ before: "v1\n", after: "v2\n" });
  expect(g.plan.record.files[0]).toMatchObject({ afterHash: sha256("v2\n"), action: "created" });
  expect(g.plan.record.files[0]!.backup).toBeUndefined();
});

test("createIfAbsent leaves a file the person edited and says so", async () => {
  const path = "/skills/a/SKILL.md";
  const f = memory({ [path]: { text: "my edit\n", mode: 0o600 } }, owned(path, "v1\n"));
  expect(await f.plan.createIfAbsent(path, "v2\n")).toBe("edited");
  expect(f.plan.pending.size).toBe(0);
  expect(f.plan.notes.join("\n")).toContain(path);
  // The record still names the file and its installed hash, so uninstall leaves it and reports it.
  expect(f.plan.record.files[0]!.afterHash).toBe(sha256("v1\n"));
});

test("createIfAbsent restores an owned file the person deleted", async () => {
  const path = "/skills/a/SKILL.md";
  const f = memory({}, owned(path, "v1\n"));
  expect(await f.plan.createIfAbsent(path, "v1\n")).toBe("restored");
  expect(f.plan.pending.get(path)).toMatchObject({ before: null, after: "v1\n" });
  expect(f.plan.record.files).toHaveLength(1);
  expect(f.plan.record.files[0]!.exact).toBe(true);
  // C4/M1: the person is told, not surprised by a file they deleted coming back.
  expect(f.plan.notes).toEqual([`restored ${path}: it was deleted; disable what installs it to keep it away`]);
});

test("removeOwned removes an unedited recorded file and forgets it", async () => {
  const path = "/skills/a/SKILL.md";
  const f = memory({ [path]: { text: "v1\n", mode: 0o600 } }, owned(path, "v1\n"));
  expect(await f.plan.removeOwned(path)).toBe("removed");
  expect(f.plan.pending.get(path)).toMatchObject({ before: "v1\n", after: null });
  expect(f.plan.record.files).toEqual([]);
  expect(f.plan.touched).toEqual([path]);
});

test("removeOwned leaves an edited file, forgets it and reports it", async () => {
  const path = "/skills/a/SKILL.md";
  const f = memory({ [path]: { text: "my edit\n", mode: 0o600 } }, owned(path, "v1\n"));
  expect(await f.plan.removeOwned(path)).toBe("edited");
  expect(f.plan.pending.size).toBe(0);
  expect(f.plan.record.files).toEqual([]);
  expect(f.plan.notes.join("\n")).toContain(path);
});

test("removeOwned never touches a path pacer did not record", async () => {
  const f = memory({ "/mine": { text: "x", mode: 0o600 } }, owned("/other", "y"));
  expect(await f.plan.removeOwned("/mine")).toBe("unowned");
  expect(f.plan.pending.size).toBe(0);
  expect(f.plan.record.files).toHaveLength(1);
});

test("removeOwned forgets a recorded file that is already gone", async () => {
  const path = "/skills/a/SKILL.md";
  const f = memory({}, owned(path, "v1\n"));
  expect(await f.plan.removeOwned(path)).toBe("absent");
  expect(f.plan.record.files).toEqual([]);
  expect(f.plan.pending.size).toBe(0);
});

test("a path the host reports as not a regular file is kept when unrecorded, and forgotten without a write when recorded", async () => {
  const { NOT_A_REGULAR_FILE } = await import("../packages/plugin-sdk/src/install/plan");
  const blocked = { text: NOT_A_REGULAR_FILE, mode: 0o600 };
  const fresh = memory({ "/s": blocked });
  expect(await fresh.plan.createIfAbsent("/s", "body\n")).toBe("kept");
  expect(fresh.plan.pending.size).toBe(0);
  expect(fresh.plan.record.files).toEqual([]);
  expect(fresh.plan.notes[0]).toContain("kept /s");
  const recorded = memory({ "/s": blocked }, owned("/s", "body\n"));
  expect(await recorded.plan.createIfAbsent("/s", "new\n")).toBe("kept");
  expect(recorded.plan.pending.size).toBe(0);
  expect(recorded.plan.record.files).toEqual([]);
  expect(recorded.plan.notes[0]).toContain("no longer a regular file");
  const gone = memory({ "/s": blocked }, owned("/s", "body\n"));
  expect(await gone.plan.removeOwned("/s")).toBe("edited");
  expect(gone.plan.pending.size).toBe(0);
  expect(gone.plan.record.files).toEqual([]);
});

test("an aborted read still propagates from createIfAbsent", async () => {
  const controller = new AbortController();
  const plan = new InstallPlan({ read: async () => { controller.abort(); return null; }, signal: controller.signal }, { now, pacerArgv: ["pacer"] }, "codex");
  await expect(plan.createIfAbsent("/s", "x\n")).rejects.toThrow("cancelled");
});
