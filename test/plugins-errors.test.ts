import { expect, test } from "bun:test";
import { join } from "node:path";
import { readFileSync } from "node:fs";
import { httpStatus, rpcError, toApiError } from "../src/api/protocol";
import { CoreError } from "../src/core/errors";
const protocolDoc = (major: 2 | 3 = 3): string => readFileSync(join(import.meta.dir, "..", "docs", major === 3 ? "protocol.md" : "protocol-v2.md"), "utf8");

test("plugin error codes map to HTTP statuses and JSON-RPC -32000", () => {
  expect([
    httpStatus("plugin_timeout"),
    httpStatus("plugin_unavailable"),
    httpStatus("plugin_refused"),
    httpStatus("capability_denied"),
    httpStatus("unknown_plugin"),
  ]).toEqual([504, 503, 422, 403, 404]);
  const e = new CoreError("plugin_timeout", "diagnostic.ping passed its 5000 ms deadline");
  expect(toApiError(e)).toEqual({ code: "plugin_timeout", message: "diagnostic.ping passed its 5000 ms deadline" });
  expect(rpcError(e)).toMatchObject({ code: -32000, data: { code: "plugin_timeout" } });
});

test("the client protocol doc lists the plugin error codes", () => {
  const doc = protocolDoc();
  for (const code of ["plugin_timeout", "plugin_unavailable", "plugin_refused", "capability_denied", "unknown_plugin"]) {
    expect(doc).toContain(`| \`${code}\` |`);
  }
});
