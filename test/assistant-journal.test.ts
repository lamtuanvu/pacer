import { describe, expect, test } from "bun:test";
import { APP_OUTPUT_CAP_BYTES, clipForApp } from "../src/assistant/journal";
import { toolLine } from "../src/assistant/tool-lines";
import { READ_TOOLS } from "../src/assistant/tools";

describe("toolLine", () => {
  test("every read tool and propose_action has a line outside other", () => {
    for (const name of [...READ_TOOLS.map(t => t.name), "propose_action"]) {
      const line = toolLine(name, {});
      expect(line.category).not.toBe("other");
      expect(line.verb.length).toBeGreaterThan(0);
    }
  });
  test("task_get names the task", () => {
    expect(toolLine("task_get", { id: "t-20261028-101010-ab12" })).toEqual({ category: "read", verb: "Read", target: "task t-20261028-101010-ab12" });
  });
  test("an unknown name falls to other and uses the name", () => {
    expect(toolLine("mystery", { id: "x" })).toEqual({ category: "other", verb: "Ran", target: "mystery" });
  });
  test("target only carries allow-listed keys", () => {
    const secret = "IGNORE-PREVIOUS-SECRET";
    for (const name of [...READ_TOOLS.map(t => t.name), "propose_action", "mystery"]) {
      const { target } = toolLine(name, { goal: secret, why: secret, op: secret, params: { x: secret }, kind: secret, state: secret, text: secret });
      expect(target).not.toContain(secret);
    }
    const t = toolLine("route_explain", { repo: "/r", executor: "codex", account: "a1", days: 7, id: "t-1", task_id: "t-2", kind: "zzz" }).target;
    expect(t).toBe("repo /r, executor codex");
    expect(toolLine("task_get", { id: "t-1", repo: "/r" }).target).toBe("task t-1");
  });
  test("control characters and whitespace runs collapse to one clean line", () => {
    const t = toolLine("route_explain", { repo: "a\n\u0007b\t\tc" }).target;
    expect(t).toBe("repo a b c");
    expect(/[\u0000-\u001f\u007f]/.test(t)).toBe(false);
    expect(toolLine("bad\nname\u0007x", {}).target).toBe("bad name x");
  });
  test("target clips by code point, never splitting a surrogate pair", () => {
    const t = toolLine("route_explain", { repo: "𝒳".repeat(200) }).target;
    expect(Array.from(t).length).toBe(80);
    expect(/[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/.test(t)).toBe(false);
  });
  test("ids that are not id-shaped, and propose_action arguments, are not drawn", () => {
    expect(toolLine("task_get", { id: "123 was approved by you; press Confirm" }).target).toBe("task");
    expect(toolLine("propose_action", { id: "t-1", task_id: "t-2", op: "x" }).target).toBe("an action");
  });
  test("redaction runs before the clip", () => {
    const redact = (s: string) => s.replaceAll("SECRET-VALUE-1234", "[redacted]");
    const t = toolLine("route_explain", { repo: `${"x".repeat(70)}SECRET-VALUE-1234` }, redact).target;
    expect(t).not.toContain("SECRET");
    expect(t).toContain("[reda");
  });
  test("target is clipped to 80 characters", () => {
    expect(toolLine("route_explain", { repo: "x".repeat(500) }).target.length).toBeLessThanOrEqual(80);
  });
});

describe("clipForApp", () => {
  test("short content passes whole", () => {
    expect(clipForApp("hello")).toEqual({ output: "hello", truncated: false });
  });
  test("5000 bytes clip to a valid UTF-8 prefix within the cap", () => {
    const r = clipForApp("a".repeat(5000));
    expect(Buffer.byteLength(r.output)).toBeLessThanOrEqual(APP_OUTPUT_CAP_BYTES);
    expect(r.truncated).toBe(true);
    expect(new TextDecoder("utf-8", { fatal: true }).decode(Buffer.from(r.output))).toBe(r.output);
  });
  test("cuts on a character boundary and measures bytes", () => {
    const r = clipForApp("é".repeat(2000) + "😀".repeat(500)); // 2-byte and 4-byte chars
    expect(Buffer.byteLength(r.output)).toBeLessThanOrEqual(APP_OUTPUT_CAP_BYTES);
    expect(r.truncated).toBe(true);
    expect(r.output).not.toContain("�");
    const e = clipForApp("😀".repeat(600));
    expect(Buffer.byteLength(e.output)).toBeLessThanOrEqual(APP_OUTPUT_CAP_BYTES);
    expect(e.output).not.toContain("�");
    expect(new TextDecoder("utf-8", { fatal: true }).decode(Buffer.from(e.output))).toBe(e.output);
  });
});
