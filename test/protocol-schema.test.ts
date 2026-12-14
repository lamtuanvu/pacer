import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { opJsonSchemas } from "../src/api/ops";

const catalog = () => JSON.parse(readFileSync(join(import.meta.dir, "..", "crates/server-ops/src/op_catalog.json"), "utf8"));


// docs/protocol.schema.json is derived from the op catalog by `cargo xtask gen`; `gen --check` guards it.
const root = join(import.meta.dir, "..");

test("every registered operation has a Params definition in the checked-in schema", () => {
  const defs = (JSON.parse(readFileSync(join(root, "docs/protocol.schema.json"), "utf8")) as { $defs: Record<string, unknown> }).$defs;
  for (const name of Object.keys(opJsonSchemas())) {
    const pascal = name.split(/[._]/).map(s => s[0]!.toUpperCase() + s.slice(1)).join("");
    expect(defs[`${pascal}Params`]).toBeDefined();
    expect(JSON.stringify(defs[`${pascal}Params`])).not.toContain('"$schema"');
  }
  const refs = [...JSON.stringify(defs).matchAll(/"\$ref":"#\/\$defs\/([^"]+)"/g)].map(m => m[1]!);
  expect(refs.filter(r => !(r in defs))).toEqual([]);
  expect(defs.TaskDelegateParams).toBeDefined();
  expect(defs.ApiError).toBeDefined();
  expect(defs.Hello).toBeDefined();
});

// The catalog is the protocol source (cargo xtask gen); until the TS server is removed, its zod op params must match it.
test("crates/server-ops/src/op_catalog.json matches the TypeScript opJsonSchemas()", () => {
  expect(catalog()).toEqual(opJsonSchemas());
});
