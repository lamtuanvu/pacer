import { expect, test } from "bun:test";
import { parse } from "@babel/parser";
import { readFileSync } from "node:fs";
import { join } from "node:path";

// B0b Task 1 residual audit. Q1 default: keep the classifier residual until B0c.
const REFUSALS = [
  "needs credential bindings, which the native process owner bridge does not carry",
  "needs host-side call options the native process owner bridge does not carry",
  "needs hosts resources, which the native process owner bridge does not serve",
  "needs a staged command input, which the native process owner bridge does not carry",
  "needs a planner borrow the native process owner bridge does not carry",
];

function visit(node: unknown, fn: (node: Record<string, unknown>) => void): void {
  if (!node || typeof node !== "object") return;
  const value = node as Record<string, unknown>;
  fn(value);
  for (const [key, child] of Object.entries(value)) {
    if (["loc", "start", "end", "range", "comments", "tokens", "leadingComments", "trailingComments", "innerComments"].includes(key)) continue;
    if (Array.isArray(child)) child.forEach(item => visit(item, fn));
    else visit(child, fn);
  }
}

function method(ast: unknown, name: string): Record<string, unknown> | undefined {
  let found: Record<string, unknown> | undefined;
  visit(ast, node => {
    if ((node.type === "ClassMethod" || node.type === "ClassPrivateMethod") &&
      (node.key as { type?: string; name?: string } | undefined)?.type === "Identifier" &&
      (node.key as { name: string }).name === name) found = node;
  });
  return found;
}

function isHostSocketTest(node: unknown): boolean {
  const test = node as {
    type?: string;
    property?: { type?: string; name?: string };
    object?: { type?: string; property?: { type?: string; name?: string }; object?: { type?: string; name?: string } };
  };
  return test.type === "MemberExpression" && test.property?.type === "Identifier" && test.property.name === "PACER_HOST_SOCKET" &&
    test.object?.type === "MemberExpression" && test.object.property?.type === "Identifier" && test.object.property.name === "env" &&
    test.object.object?.type === "Identifier" && test.object.object.name === "ctx";
}

function pluginUnavailablePrefixes(root: unknown): string[] {
  const prefixes: string[] = [];
  visit(root, node => {
    if (node.type !== "ThrowStatement") return;
    const argument = node.argument as {
      type?: string;
      callee?: { type?: string; name?: string };
      arguments?: Array<Record<string, unknown>>;
    } | undefined;
    if (argument?.type !== "NewExpression" || argument.callee?.type !== "Identifier" || argument.callee.name !== "CoreError") return;
    const [code, message] = argument.arguments ?? [];
    if ((code as { type?: string; value?: string } | undefined)?.type !== "StringLiteral" ||
      (code as { value: string }).value !== "plugin_unavailable") return;
    const template = message as {
      type?: string;
      expressions?: Array<{ type?: string; name?: string }>;
      quasis?: Array<{ value?: { cooked?: string } }>;
    } | undefined;
    if (template?.type !== "TemplateLiteral" || template.expressions?.length !== 1 ||
      template.expressions[0]?.type !== "Identifier" || template.expressions[0].name !== "method" ||
      template.quasis?.length !== 2 || template.quasis[0]?.value?.cooked !== "") return;
    prefixes.push((template.quasis[1]?.value?.cooked ?? "").replace(/^ /, ""));
  });
  return prefixes;
}

test("native owner residual refusals match the B0b audit table", () => {
  const source = readFileSync(join(import.meta.dir, "../src/plugins/registry.ts"), "utf8");
  const ast = parse(source, { sourceType: "module", plugins: ["typescript"] });
  const call = method(ast, "call");
  const native = method(ast, "callNativeOwner");
  if (!call) throw new Error("PluginRegistry.call not found");
  if (!native) throw new Error("PluginRegistry.callNativeOwner not found");
  const socketBlocks: unknown[] = [];
  visit(call, node => {
    if (node.type === "IfStatement" && isHostSocketTest(node.test)) socketBlocks.push(node.consequent);
  });
  if (!socketBlocks.length) throw new Error("call() PACER_HOST_SOCKET block not found");
  expect([
    ...socketBlocks.flatMap(pluginUnavailablePrefixes),
    ...pluginUnavailablePrefixes(native),
  ]).toEqual(REFUSALS);
});
