import { expect, test } from "bun:test";
import { manifestSchema, PLUGIN_PROTOCOL_VERSION, EXTENSION_METHODS, EXTENSION_POINTS, CAPABILITIES, CAPABILITY_METHODS } from "../src/plugins/protocol";

const seen = { discoveryId: "a".repeat(26) };

test("pairing arrived in 1.5.0: the pairing point, its method and the net.p2p capability", () => {
  expect(PLUGIN_PROTOCOL_VERSION).toBe("1.13.0");
  expect(EXTENSION_POINTS).toContain("pairing");
  expect(CAPABILITIES).toContain("net.p2p");
  const start = EXTENSION_METHODS["pairing.start"]!;
  expect(start.deadlineMs).toBe(5000);
  expect(start.params.safeParse({ discoveryId: seen.discoveryId, name: "studio", hints: "" }).success).toBe(true);
  expect(start.params.safeParse({ discoveryId: "nope", name: "studio", hints: "" }).success).toBe(false);
  expect(start.params.safeParse({ discoveryId: seen.discoveryId, name: "x".repeat(65), hints: "" }).success).toBe(false);
  expect(start.params.safeParse({ discoveryId: seen.discoveryId, name: "x", hints: "h".repeat(201) }).success).toBe(false);
  expect(start.result.safeParse({ accepted: true }).success).toBe(true);
  expect(start.result.safeParse({ bogus: 1 }).success).toBe(false);
  // Declarative: no host methods yet.
  expect(Object.keys(CAPABILITY_METHODS).some(m => m.startsWith("capability.net.p2p"))).toBe(false);
});

test("contributes.pairing requires net.p2p and host >= 1.5.0", () => {
  const base = { id: "demo", version: "1.0.0", publisher: "t", contributes: { pairing: {} } };
  expect(() => manifestSchema.parse({ ...base, host: ">=1.5.0" })).toThrow(/declares net.p2p/);
  expect(() => manifestSchema.parse({ ...base, host: "^1", capabilities: [{ name: "net.p2p" }] })).toThrow(/>=1.5.0/);
  expect(() => manifestSchema.parse({ ...base, host: "^1.4.0", capabilities: [{ name: "net.p2p" }] })).toThrow(/>=1.5.0/);
  expect(manifestSchema.parse({ ...base, host: ">=1.5.0", capabilities: [{ name: "net.p2p" }] }).id).toBe("demo");
  // net.p2p alone is fine on older host ranges; only the pairing contribution needs the floor.
  expect(manifestSchema.parse({ id: "demo", version: "1.0.0", publisher: "t", host: "^1", capabilities: [{ name: "net.p2p" }] }).id).toBe("demo");
});
