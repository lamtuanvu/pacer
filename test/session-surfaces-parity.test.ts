import { expect, test } from "bun:test";
import { readFileSync, writeFileSync } from "node:fs";
import { recordSurfaces } from "../scripts/golden/session-surfaces";
test("CLI, terminal launch and HTTP session policy match TS golden", async () => {
  const path = new URL(
      "./fixtures/sessions/surfaces-parity.json",
      import.meta.url,
    ),
    rows = await recordSurfaces();
  if (process.env.UPDATE_SESSION_GOLDENS === "1")
    writeFileSync(path, JSON.stringify(rows, null, 2) + "\n");
  expect(rows).toEqual(JSON.parse(readFileSync(path, "utf8")));
}, 30000);
