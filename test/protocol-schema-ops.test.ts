import { expect, test } from "bun:test";
import { z } from "zod";
import { OPS, opNames } from "../src/api/ops";
import { OP_SCHEMAS, type OpName } from "@pacer/protocol-schema/client/ops";
import { PROTOCOL_VERSION, PREVIOUS } from "@pacer/protocol-schema/client/protocol";

const ABSOLUTE_PATH_OPS = new Set(["canvas.project.open", "canvas.project.create", "canvas.project.export"]);

// Ops the Rust build serves natively whose TypeScript handlers were removed (S5.4). The package schema stays the
// protocol source of truth for the app, the CLI and the Rust op catalog; delete an entry only with its schema.
const NATIVE_ONLY_OPS = ["discovery.list", "discovery.network.get", "discovery.network.set", "discovery.respond", "discovery.set"];

test("every registered op has exactly one package schema, and the registry uses it", () => {
  expect(Object.keys(OP_SCHEMAS).sort()).toEqual([...opNames(), ...NATIVE_ONLY_OPS].sort());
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

test("protocol versions come from the package", () => {
  expect(PROTOCOL_VERSION).toBe("3.0.0");
  expect(PREVIOUS).toBe("2.8.0");
});
