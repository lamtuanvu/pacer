import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { z } from "zod";
import { OPS, opNames } from "../src/api/ops";
import { OP_SCHEMAS, opJsonSchemas, type OpName } from "@pacer/protocol-schema/client/ops";
import { PROTOCOL_VERSION, PREVIOUS } from "@pacer/protocol-schema/client/protocol";
import { clientProtocolSchema } from "../scripts/protocol-doc";

const ABSOLUTE_PATH_OPS = new Set(["canvas.project.open", "canvas.project.create", "canvas.project.export"]);

test("every registered op has exactly one package schema, and the registry uses it", () => {
  expect(Object.keys(OP_SCHEMAS).sort()).toEqual(opNames());
  for (const name of opNames()) {
    const schema = OP_SCHEMAS[name as OpName];
    expect(OPS[name]!.description).toBe(schema.description);
    if (name === "task.delegate" || ABSOLUTE_PATH_OPS.has(name)) {
      // The daemon swaps in the git-aware base check, or the platform absolute-path rule; the package keeps the pure shape check.
      expect(z.toJSONSchema(OPS[name]!.params)).toEqual(z.toJSONSchema(schema.params));
    } else {
      expect(OPS[name]!.params).toBe(schema.params);
    }
  }
});

test("docs/protocol.schema.json is byte-identical to the package's output", () => {
  expect(readFileSync(join(import.meta.dir, "..", "docs", "protocol.schema.json"), "utf8")).toBe(JSON.stringify(clientProtocolSchema(), null, 2) + "\n");
  for (const [name, entry] of Object.entries(opJsonSchemas())) expect(entry.params).toEqual(z.toJSONSchema(OPS[name]!.params));
});

test("protocol versions come from the package", () => {
  expect(PROTOCOL_VERSION).toBe("3.0.0");
  expect(PREVIOUS).toBe("2.8.0");
});
