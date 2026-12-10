import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { helloBody } from "../src/api/protocol";
import { opNames } from "../src/api/ops";
import { V3_CURSOR_BASE } from "../src/api/events";

// The docs are rendered and freshness-checked by `cargo xtask docs --check`; these tests read the committed files.
const protocolDoc = (): string => readFileSync(join(import.meta.dir, "..", "docs", "protocol.md"), "utf8");

test("docs/protocol.md documents every registered operation (freshness: cargo xtask docs --check)", () => {
  const doc = protocolDoc();
  for (const name of opNames()) expect(doc).toContain(`### \`${name}\``);
});

test("2.2+ hello advertises attention, activity and repository operations", () => {
  const hello = helloBody();
  expect(hello.protocol).toBe("3.0.0");
  for (const op of ["attention.dismiss", "attention.snooze", "task.retry_options", "activity.list", "repo.list", "repo.add", "repo.remove"]) expect(hello.ops).toContain(op);
  for (const text of ["ui.open", "expect_rev", "POST /v3/session/exchange", "## Activity", "## Attention and actions"]) expect(protocolDoc()).toContain(text);
});

test("protocol v3 docs match the selected schemas and routes",()=>{
 const doc=protocolDoc();
 expect(doc).toContain("GET /v3/snapshot");
 expect(doc).not.toContain("retain the legacy summary array");expect(doc).not.toContain("`budget`, `task`, `mode`, `alert`");
 expect(doc).toContain("3.0.0");
 const schema=doc.split("### `task.review`")[1]!.split("###")[0]!;
 expect(schema).toContain('"verdict"');
});

test("desktop image transport and errors are documented", () => {
  const current = protocolDoc();
  for (const value of ["`not_found` | 404", "POST /v3/desktop/capture/<request_id>/image", "GET /v3/desktop/capture/<request_id>/image", "X-Pacer-Capture-Worker", "X-Pacer-Capture-Metadata", "128 MiB decoded", "desktop.capture.register"])
    expect(current).toContain(value);
});

test("run entity events are in the v3 hello and documented", () => {
  expect(helloBody().events).toContain("run");
  const doc = protocolDoc();
  expect(doc).toContain("The `run` entity event");
  expect(V3_CURSOR_BASE).toBeGreaterThan(0);
});
