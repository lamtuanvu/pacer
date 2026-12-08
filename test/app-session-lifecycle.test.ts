import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { checkSession, createSession, endSession, SESSION_SECONDS, TERMINAL_SESSION_SECONDS } from "../src/serve/app-auth";
import { fakeCtx } from "./helpers";

const records = (pacerHome: string): { expiresAt: number }[] => JSON.parse(readFileSync(join(pacerHome, "app", "sessions.json"), "utf8"));
const at = (ctx: ReturnType<typeof fakeCtx>, seconds: number) => ({ ...ctx, now: ctx.now + seconds });

test("ending a session removes that one and no other", () => {
  const ctx = fakeCtx();
  const a = createSession(ctx), b = createSession(ctx);
  expect(endSession(ctx, a)).toBe(true);
  expect(checkSession(ctx, a)).toBe(false);
  expect(checkSession(ctx, b)).toBe(true);
  expect(endSession(ctx, a)).toBe(false);
  expect(records(ctx.pacerHome).length).toBe(1);
});

test("P3-R19: the session store is main's: no cap on records and no lock directory", () => {
  const ctx = fakeCtx();
  const first = createSession(ctx);
  for (let i = 0; i < 300; i++) createSession(ctx);
  expect(records(ctx.pacerHome).length).toBe(301);
  expect(checkSession(ctx, first)).toBe(true);
  expect(require("node:fs").readdirSync(join(ctx.pacerHome, "app")).filter((n: string) => n.includes("lock"))).toEqual([]);
});

test("P3-R19: a terminal session expires in about two minutes, and its expiry does not slide to a month", () => {
  const ctx = fakeCtx();
  const value = createSession(ctx, { terminal: true });
  expect(TERMINAL_SESSION_SECONDS).toBeGreaterThanOrEqual(90);
  expect(TERMINAL_SESSION_SECONDS).toBeLessThanOrEqual(150);
  expect(records(ctx.pacerHome)[0]!.expiresAt - ctx.now).toBe(TERMINAL_SESSION_SECONDS);
  expect(checkSession(at(ctx, 30), value)).toBe(true);
  // Used within the window it stays good, so a call and the requests that follow it are not cut off; it never becomes a 30-day session.
  expect(records(ctx.pacerHome)[0]!.expiresAt - ctx.now).toBeLessThan(SESSION_SECONDS / 100);
  let now = 30;
  for (let i = 0; i < 6; i++) { now += 50; expect(checkSession(at(ctx, now), value)).toBe(true); }
  // Not used for two minutes, it is gone, and ending it afterwards is harmless.
  expect(checkSession(at(ctx, now + TERMINAL_SESSION_SECONDS + 5), value)).toBe(false);
  expect(endSession(at(ctx, now + TERMINAL_SESSION_SECONDS + 5), value)).toBe(false);
  // An app session still lasts a month.
  const app = createSession(ctx);
  expect(checkSession(at(ctx, 86400 * 29), app)).toBe(true);
});
