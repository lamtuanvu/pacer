import { expect, test } from "bun:test";
import { readFileSync, writeFileSync } from "node:fs";
import { recordSessionWs } from "../scripts/golden/session-ws";
/**
 * Cross-runtime parity for the session WebSocket handler. The golden was captured
 * from the TypeScript reference (`src/serve/session-ws.ts`); the native Rust
 * handler (`crates/server/src/serve/session_ws.rs`) is exercised by the
 * `session_ws` integration tests in `crates/server/src/serve/tests/session_ws.rs`.
 * This test pins the wire contract the native side must reproduce.
 */
test("native session WebSocket wire contract matches the TS reference", async () => {
  const path = new URL("./fixtures/sessions/ws-parity.json", import.meta.url),
    rows = await recordSessionWs();
  if (process.env.UPDATE_SESSION_GOLDENS === "1")
    writeFileSync(path, JSON.stringify(rows, null, 2) + "\n");
  expect(rows).toEqual(JSON.parse(readFileSync(path, "utf8")));
});