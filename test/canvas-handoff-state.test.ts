// The canvas shows a board's handoff (phase 5) from the file the handoff wrote: when, and whether the board changed since.
import { createHash } from "node:crypto";
import { mkdirSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { expect, test } from "bun:test";
import { writeIndexFile } from "../src/canvas/files";
import { readHandoff } from "../src/canvas/handoff-state";
import { projectState } from "../src/canvas/scan";
import { openProject, upsertView } from "../src/canvas/store";
import { callOp } from "../src/api/ops";
import { fakeCtx, tmpDir } from "./helpers";

const sha = (t: string) => createHash("sha256").update(t).digest("hex");
const accept = (hash: string, extra: object = {}) => JSON.stringify({ v: 1, board: "home", hash, viewport: { w: 1440, h: 900 }, theme: "light", points: [{}, {}, {}], ...extra });

function setup() {
  const ctx = fakeCtx(); mkdirSync(ctx.pacerHome, { recursive: true });
  const root = join(tmpDir(), "design"); mkdirSync(join(root, "handoff"), { recursive: true });
  writeIndexFile(root, { v: 1, name: "D", boards: [{ id: "home", file: "home.html", title: "Home", x: 0, y: 0, w: 100, h: 100, status: "draft" }] });
  writeFileSync(join(root, "home.html"), "<p>one</p>");
  const project = openProject(ctx, { root, repo: null, relPath: null, name: "D" });
  upsertView(ctx, { projectId: project.id, view: "base", root, taskId: null, state: "ok" });
  return { ctx, root, project };
}
const home = (ctx: ReturnType<typeof fakeCtx>, id: string) => projectState(ctx, id).boards.find(b => b.id === "home")!;

test("a board with no handoff file has no handoff", () => {
  const { ctx, project } = setup();
  expect(home(ctx, project.id).handoff).toBeUndefined();
});

test("a handoff of the board's content is current, and stale once the board changes", () => {
  const { ctx, root, project } = setup();
  writeFileSync(join(root, "handoff", "home.accept.json"), accept(sha("<p>one</p>")));
  expect(home(ctx, project.id).handoff).toMatchObject({ points: 3, viewport: { w: 1440, h: 900 }, theme: "light", stale: false });
  expect(home(ctx, project.id).handoff!.at).toBeGreaterThan(0);
  writeFileSync(join(root, "home.html"), "<p>two</p>");
  expect(home(ctx, project.id).handoff!.stale).toBe(true);
});

test("a file that is not a handoff of this board, or that leaves the folder, is no handoff", () => {
  const { root } = setup();
  const file = join(root, "handoff", "home.accept.json");
  for (const text of ["not json", accept("x", { board: "other" }), accept("x", { v: 2 }), accept("x", { theme: "blue" }), JSON.stringify({ v: 1 })]) {
    writeFileSync(file, text);
    expect(readHandoff(root, "home", "x")).toBeNull();
  }
  const out = join(tmpDir(), "out.json"); writeFileSync(out, accept("x"));
  writeFileSync(join(root, "handoff", "link.accept.json"), "");
  symlinkSync(out, join(root, "handoff", "evil.accept.json"));
  expect(readHandoff(root, "evil", "x")).toBeNull();
});

test("canvas.board.get names the latest comparison, the pictures and whether the board changed since", async () => {
  const { ctx, root, project } = setup();
  const { recordVerify } = await import("../src/canvas/findings");
  const { registerShots } = await import("../src/canvas/shots");
  const hash = home(ctx, project.id).hash!;
  const png = join(ctx.pacerHome, "canvas", "built", project.id, "home", "1440x900-light.png"); mkdirSync(join(png, ".."), { recursive: true }); writeFileSync(png, "x");
  const stored = recordVerify(ctx, project.id, "base", "home", { board: "home", hash, url: "http://127.0.0.1:5173/", matched: 5, extraElements: 2, at: 1, mismatches: [{ key: "k", selector: "h1", kind: "style", property: "color", expected: "#000", actual: "#111" }] });
  const ids = registerShots(ctx, project.id, "base", "home", { built: png, board: null, viewport: { w: 1440, h: 900 }, theme: "light" }, stored.at);
  const got = await callOp(ctx, "canvas.board.get", { id: project.id, board: "home" }) as { compared?: { result: { mismatches: unknown[] }; stale: boolean; shots: { built: string | null; board: string | null } } };
  expect(got.compared!.result.mismatches).toHaveLength(1);
  expect(got.compared!.stale).toBe(false);
  expect(got.compared!.shots).toMatchObject({ built: ids.built, board: null });
  writeFileSync(join(root, "home.html"), "<p>two</p>");
  expect(((await callOp(ctx, "canvas.board.get", { id: project.id, board: "home" })) as { compared?: { stale: boolean } }).compared!.stale).toBe(true);
});

test("pictures belong to the run that made the result: a later result without them, or a person's ad-hoc report, shows none (I-4)", async () => {
  const { ctx, root, project } = setup();
  const { recordVerify } = await import("../src/canvas/findings");
  const { registerShots, recordAttempt, lastAttempt } = await import("../src/canvas/shots");
  const hash = home(ctx, project.id).hash!;
  const png = join(ctx.pacerHome, "canvas", "built", project.id, "home", "1440x900-light-run-aaaa.png"); mkdirSync(join(png, ".."), { recursive: true }); writeFileSync(png, "x");
  const result = { board: "home", hash, url: "http://127.0.0.1:5173/", matched: 1, extraElements: 0, at: 1, mismatches: [] };
  const first = recordVerify(ctx, project.id, "base", "home", result);
  registerShots(ctx, project.id, "base", "home", { built: png, board: null, viewport: { w: 1440, h: 900 }, theme: "light" }, first.at);
  const get = async () => (await callOp(ctx, "canvas.board.get", { id: project.id, board: "home" })) as { compared?: { shots: unknown }; attempt?: unknown };
  expect((await get()).compared!.shots).not.toBeNull();
  // A result recorded later with no pictures (a run that made none): the old pictures are not shown with it.
  await new Promise(r => setTimeout(r, 5));
  recordVerify(ctx, project.id, "base", "home", { ...result, url: "http://127.0.0.1:9999/" });
  expect((await get()).compared!.shots).toBeNull();
  // A failed attempt is kept and named; a registered run clears it.
  recordAttempt(ctx, project.id, "base", "home", { url: "http://192.168.1.20:5173/", code: "invalid_input", message: "Only loopback addresses", at: 5 });
  expect(lastAttempt(ctx, project.id, "base", "home")).toMatchObject({ code: "invalid_input" });
  expect(((await get()).attempt as { url: string }).url).toBe("http://192.168.1.20:5173/");
  expect(projectState(ctx, project.id).boards[0]!.attempt).toEqual({ at: 5 });
  const again = recordVerify(ctx, project.id, "base", "home", result);
  registerShots(ctx, project.id, "base", "home", { built: png, board: null, viewport: { w: 1440, h: 900 }, theme: "light" }, again.at);
  expect((await get()).attempt).toBeUndefined();
  writeFileSync(join(root, "home.html"), "<p>x</p>");
});

test("compared pictures come back as base64 only when asked", async () => {
  const { ctx, project } = setup();
  const { recordVerify } = await import("../src/canvas/findings");
  const { registerShots } = await import("../src/canvas/shots");
  const hash = home(ctx, project.id).hash!;
  const png = join(ctx.pacerHome, "canvas", "built", project.id, "home", "1440x900-light-run-bbbb.png"); mkdirSync(join(png, ".."), { recursive: true }); writeFileSync(png, "PNGDATA");
  const stored = recordVerify(ctx, project.id, "base", "home", { board: "home", hash, url: "http://127.0.0.1:5173/", matched: 1, extraElements: 0, at: 1, mismatches: [] });
  registerShots(ctx, project.id, "base", "home", { built: png, board: null, viewport: { w: 1440, h: 900 }, theme: "light" }, stored.at);
  const plain = await callOp(ctx, "canvas.board.get", { id: project.id, board: "home" }) as { compared: { pictures?: unknown } };
  expect(plain.compared.pictures).toBeUndefined();
  const withPictures = await callOp(ctx, "canvas.board.get", { id: project.id, board: "home", pictures: true }) as { compared: { pictures: { built: string | null; board: string | null } } };
  expect(Buffer.from(withPictures.compared.pictures.built!, "base64").toString()).toBe("PNGDATA");
  expect(withPictures.compared.pictures.board).toBeNull();
});

test("the real approval flow: a changed board lapses its approval, and approving it again shows an approved board whose handoff is still out of date (M-2)", async () => {
  const { ctx, root, project } = setup();
  const HUMAN = { participant: "human" };
  const rev = () => projectState(ctx, project.id).project.rev;
  await callOp(ctx, "canvas.board.set", { id: project.id, board: "home", expect_rev: rev(), status: "approved" }, HUMAN);
  writeFileSync(join(root, "handoff", "home.accept.json"), accept(sha("<p>one</p>")));
  expect(home(ctx, project.id)).toMatchObject({ status: "approved", handoff: { stale: false } });
  writeFileSync(join(root, "home.html"), "<p>two</p>");
  // The approval is of the old content, so the board is Ready, and its handoff is out of date.
  expect(home(ctx, project.id)).toMatchObject({ status: "ready", handoff: { stale: true } });
  await callOp(ctx, "canvas.board.set", { id: project.id, board: "home", expect_rev: rev(), status: "approved" }, HUMAN);
  expect(home(ctx, project.id)).toMatchObject({ status: "approved", handoff: { stale: true } });
});

test("a handoff file is parsed again only when it changed", () => {
  const { ctx, root, project } = setup();
  const file = join(root, "handoff", "home.accept.json");
  writeFileSync(file, accept(sha("<p>one</p>")));
  expect(home(ctx, project.id).handoff).toMatchObject({ points: 3 });
  writeFileSync(file, accept(sha("<p>one</p>"), { points: [{}, {}, {}, {}, {}] }));
  expect(home(ctx, project.id).handoff).toMatchObject({ points: 5 });
});

test("pictures are bounded per response: one at a time when asked by name, and both only while they fit together", async () => {
  const { ctx, project } = setup();
  const { recordVerify } = await import("../src/canvas/findings");
  const { registerShots } = await import("../src/canvas/shots");
  const hash = home(ctx, project.id).hash!;
  const dir = join(ctx.pacerHome, "canvas", "built", project.id, "home"); mkdirSync(dir, { recursive: true });
  const built = join(dir, "1440x900-light-run-cccc.png"), board = join(dir, "1440x900-light-board.png");
  writeFileSync(built, Buffer.alloc(5 * 1024 * 1024, 1)); writeFileSync(board, Buffer.alloc(5 * 1024 * 1024, 2));
  const stored = recordVerify(ctx, project.id, "base", "home", { board: "home", hash, url: "http://127.0.0.1:5173/", matched: 1, extraElements: 0, at: 1, mismatches: [] });
  registerShots(ctx, project.id, "base", "home", { built, board, viewport: { w: 1440, h: 900 }, theme: "light" }, stored.at);
  type Got = { compared: { pictures: { built: string | null; board: string | null; next?: string[] } } };
  const both = await callOp(ctx, "canvas.board.get", { id: project.id, board: "home", pictures: true }) as Got;
  expect(both.compared.pictures.built).not.toBeNull();
  expect(both.compared.pictures.board).toBeNull();
  expect(both.compared.pictures.next).toEqual(["board"]);
  const one = await callOp(ctx, "canvas.board.get", { id: project.id, board: "home", pictures: "board" }) as Got;
  expect(one.compared.pictures.built).toBeNull();
  expect(Buffer.from(one.compared.pictures.board!, "base64")[0]).toBe(2);
});
