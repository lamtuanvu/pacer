// GET /v3/canvas/<project>/shots/<id>: the pictures of a comparison, after app auth, served like a run's artifacts.
import { expect, test } from "bun:test";
import { mkdirSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { latestShots, registerShots, shotFile } from "../src/canvas/shots";
import { clearSessions, createSession } from "../src/serve/app-auth";
import { canvasShotRoute } from "../src/serve/canvas-shot-routes";
import { startServer } from "../src/serve/http";
import { fakeCtx } from "./helpers";

const PNG = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3]);
const A = "cnv_aaaaaaaaaa", B = "cnv_bbbbbbbbbb";

function setup() {
  const ctx = fakeCtx({ which: () => null });
  const built = join(ctx.pacerHome, "canvas", "built", A, "home"), shots = join(ctx.pacerHome, "canvas", "shots", A, "home");
  mkdirSync(built, { recursive: true }); mkdirSync(shots, { recursive: true });
  const builtPng = join(built, "1440x900-light.png"), boardPng = join(shots, "k-1440x900-light.png");
  writeFileSync(builtPng, PNG); writeFileSync(boardPng, PNG);
  const ids = registerShots(ctx, A, "base", "home", { built: builtPng, board: boardPng, viewport: { w: 1440, h: 900 }, theme: "light" }, 1);
  return { ctx, ids, builtPng, boardPng };
}
const get = (ctx: ReturnType<typeof fakeCtx>, project: string, id: string) => canvasShotRoute(new Request(`http://127.0.0.1/v3/canvas/${project}/shots/${id}`), ctx);

test("serves a picture of the project as image/png with a locked-down policy", async () => {
  const { ctx, ids } = setup();
  const res = (await get(ctx, A, ids.built!))!;
  expect(res.status).toBe(200);
  expect(res.headers.get("Content-Type")).toBe("image/png");
  expect(res.headers.get("Content-Security-Policy")).toBe("default-src 'none'");
  expect(res.headers.get("X-Content-Type-Options")).toBe("nosniff");
  expect(new Uint8Array(await res.arrayBuffer())).toEqual(PNG);
  expect((await get(ctx, A, ids.board!))!.status).toBe(200);
  expect(latestShots(ctx, A, "base", "home")).toMatchObject({ viewport: { w: 1440, h: 900 }, theme: "light" });
});

test("refuses an id of another project, an unknown id, and anything that is not an id", async () => {
  const { ctx, ids } = setup();
  expect((await get(ctx, B, ids.built!))!.status).toBe(404);
  expect((await get(ctx, A, "shot_000000000000"))!.status).toBe(404);
  for (const bad of ["..%2F..%2Fstate%2Ftasks.db", "..", "%2e%2e", "shot_../x", "x"]) expect((await get(ctx, A, bad))?.status ?? 404).toBe(404);
  expect(await canvasShotRoute(new Request(`http://127.0.0.1/v3/canvas/${A}/shots/a/b`), ctx)).toBeNull();
  expect((await canvasShotRoute(new Request(`http://127.0.0.1/v3/canvas/${A}/shots/${ids.built}`, { method: "POST" }), ctx))!.status).toBe(405);
});

test("a registered picture whose file left the canvas folder, or is gone, is not served", async () => {
  const { ctx, ids, builtPng } = setup();
  const index = join(ctx.pacerHome, "canvas", "built", A, "shots.json");
  // A forged index entry cannot climb out of the canvas folder.
  const raw = JSON.parse(await Bun.file(index).text());
  raw.shots[ids.built!].path = "../../state/tasks.db.png";
  writeFileSync(join(ctx.pacerHome, "state-secret.png"), PNG);
  writeFileSync(index, JSON.stringify(raw));
  expect(shotFile(ctx, A, ids.built!)).toBeNull();
  // A symlink inside the folder that points out is refused too.
  const out = join(ctx.pacerHome, "outside.png"); writeFileSync(out, PNG);
  const link = join(ctx.pacerHome, "canvas", "built", A, "home", "link.png"); symlinkSync(out, link);
  raw.shots[ids.built!].path = "built/" + A + "/home/link.png";
  writeFileSync(index, JSON.stringify(raw));
  expect(shotFile(ctx, A, ids.built!)).toBeNull();
  raw.shots[ids.built!].path = `built/${A}/home/1440x900-light.png`;
  writeFileSync(index, JSON.stringify(raw));
  expect(shotFile(ctx, A, ids.built!)).not.toBeNull();
  require("node:fs").rmSync(builtPng);
  expect((await get(ctx, A, ids.built!))!.status).toBe(404);
});

test("a new run replaces the ids of the one before", () => {
  const { ctx, ids, builtPng } = setup();
  const again = registerShots(ctx, A, "base", "home", { built: builtPng, board: null, viewport: { w: 390, h: 844 }, theme: "dark" }, 2);
  expect(again.board).toBeNull();
  expect(shotFile(ctx, A, ids.built!)).toBeNull();
  expect(shotFile(ctx, A, again.built!)).not.toBeNull();
});

test("the service answers the route only to the app's own auth", async () => {
  const { ctx, ids } = setup();
  const server = startServer(() => ctx, { port: 0, pumpMs: 0 });
  const url = `http://127.0.0.1:${server.port}/v3/canvas/${A}/shots/${ids.built}`;
  try {
    for (const headers of [{}, { Authorization: "Bearer wrong" }, { Cookie: "pacer_session=wrong" }] as Record<string, string>[]) expect((await fetch(url, { headers })).status).toBe(401);
    const cookie = `pacer_session=${createSession(ctx)}`;
    const ok = await fetch(url, { headers: { Cookie: cookie } });
    expect(ok.status).toBe(200);
    expect(ok.headers.get("content-type")).toBe("image/png");
    expect(ok.headers.get("content-security-policy")).toBe("default-src 'none'");
    expect((await fetch(url, { headers: { Cookie: cookie, "Sec-Fetch-Site": "cross-site" } })).status).toBe(403);
    clearSessions(ctx);
    expect((await fetch(url, { headers: { Cookie: cookie } })).status).toBe(401);
  } finally { await server.stop(); }
});
