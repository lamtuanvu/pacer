import { expect, test } from "bun:test";
import { buildOracle, oraclePath, widthsPath } from "../scripts/replay-gate/oracle";
import { buildExtended, extendedPath } from "../scripts/replay-gate/extended";

test("committed xterm oracle matches @xterm/headless at HEAD", async () => {
  const { oracle, widths } = await buildOracle();
  expect(oracle).toEqual(await Bun.file(oraclePath).json());
  expect(widths).toEqual(await Bun.file(widthsPath).json());
}, 120_000);

test("committed extended corpus matches its generator", async () => {
  expect(await Bun.file(extendedPath).text()).toBe(buildExtended().text);
});
