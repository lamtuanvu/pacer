import { expect, test } from "bun:test";
import { BRIDGE_SOURCE } from "../src/canvas/bridge";
import { scriptLiteral } from "../src/canvas/script-literal";

test("a value cannot close the script element or end a line, and still reads back as itself", () => {
  const value = { a: "</script><!--", b: "x\u2028y\u2029z", c: ["<>&"] };
  const text = scriptLiteral(value);
  expect(text).not.toMatch(/[<>\u2028\u2029]/);
  expect(text.toLowerCase()).not.toContain("</script");
  expect(JSON.parse(text)).toEqual(value);
  expect(eval(`(${text})`)).toEqual(value);
});

test("the built bridge script carries no character that could end its element early", () => {
  expect(BRIDGE_SOURCE.toLowerCase()).not.toContain("</script");
  expect(BRIDGE_SOURCE).toContain('"pacer-canvas-init"');
});
