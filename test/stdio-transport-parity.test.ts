import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { helloBody } from "../src/api/protocol";

test("Rust stdio hello inventory matches the TypeScript protocol", () => {
  const generated = JSON.parse(readFileSync(join(import.meta.dir, "../crates/core-stdio/src/stdio_hello.json"), "utf8"));
  // coreBuild describes the running core, so the Rust proxy asks the core for it at runtime.
  // pacer changes with every release, so the Rust proxy uses its own build version.
  const { coreBuild: _coreBuild, pacer: _v3Pacer, ...v3 } = helloBody();
  // The Rust service answers every discovery.* operation alone (S5.4); TypeScript no longer registers them.
  const rustOnly = (name: string) => name.startsWith("discovery.");
  expect({ v3: { ...generated.v3, ops: generated.v3.ops.filter((name: string) => !rustOnly(name)) } }).toEqual({ v3 });
  expect(generated.v3.ops.filter(rustOnly).length).toBeGreaterThan(0);
  expect(generated.v3.coreBuild).toBeUndefined();
  expect(generated.v3.pacer).toBeUndefined();
  expect(generated.v3).not.toHaveProperty("previous");
});
