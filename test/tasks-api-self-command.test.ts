import { expect, test } from "bun:test";
import { selfCommand } from "../src/tasks/api";
test("selfCommand prefers an executable PACER_BIN", () => {
  expect(selfCommand(["/bun", "/repo/src/cli.ts"], "/bun", { PACER_BIN: "/usr/local/bin/pacer" }, () => true)).toEqual(["/usr/local/bin/pacer"]);
  expect(selfCommand(["/bun", "/repo/src/cli.ts"], "/bun", { PACER_BIN: "/missing" }, () => false)).toEqual(["/bun", "/repo/src/cli.ts"]);
  expect(selfCommand(["/bin/pacer-core"], "/bin/pacer-core", {}, () => true)).toEqual(["/bin/pacer-core"]);
});