/**
 * The native front door as a session WebSocket server for tests that used to open
 * sessions on the TypeScript `startServer`. Session WebSockets are answered by the
 * Rust door (`crates/server/src/serve/session_ws.rs`); the TypeScript core no longer
 * upgrades them. The door reads the same homes the TypeScript fixtures write.
 */
import { readFileSync } from "node:fs";
import { join } from "node:path";
import type { Ctx } from "../src/types";
import { closedPort, spawnPinned } from "./port-isolation";

export const door = process.env.PACER_TEST_NATIVE_FRONT_DOOR;
const core = JSON.stringify([process.execPath, join(import.meta.dir, "../src/cli.ts")]);

export type SessionDoor = { port: number; token: string; stop(): Promise<void> };

/** Starts the door over `ctx`'s home and waits until it answers. */
export async function startSessionDoor(ctx: Pick<Ctx, "home" | "pacerHome" | "env">): Promise<SessionDoor> {
  if (!door) throw new Error("PACER_TEST_NATIVE_FRONT_DOOR is not set");
  const port = closedPort();
  const child = spawnPinned([door, "serve", "--port", port], {
    cwd: ctx.home,
    stdin: "ignore",
    stdout: "ignore",
    stderr: "ignore",
    env: {
      ...Object.fromEntries(Object.entries(ctx.env).filter(([, value]) => typeof value === "string")),
      HOME: ctx.home, PACER_HOME: ctx.pacerHome, PATH: process.env.PATH, PACER_CORE_ARGV: core, PACER_PORT: port,
      PACER_NO_UPDATE_CHECK: "1", PACER_NO_SELF_REPAIR: "1", PACER_DISCOVERY: "off",
    },
  });
  const base = `http://127.0.0.1:${port}`;
  let token = "", ready = false;
  for (let n = 0; n < 1000 && !ready; n++) {
    try {
      token = readFileSync(join(ctx.pacerHome, "token"), "utf8").trim();
      ready = (await fetch(base + "/v3/hello", { headers: { Authorization: `Bearer ${token}` }, signal: AbortSignal.timeout(500) })).ok;
    } catch {}
    if (!ready) await Bun.sleep(20);
  }
  if (!ready) { child.kill("SIGTERM"); await child.exited; throw new Error("the native front door did not start"); }
  return {
    port: Number(port),
    token,
    stop: async () => { child.kill("SIGTERM"); await child.exited; },
  };
}
