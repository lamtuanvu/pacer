// The design skill names only commands, flags and tools that exist, in the code as it is now, and the critique rubric tool.
import { expect, test } from "bun:test";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import skill from "../plugins/pacer-design/skill/design.md" with { type: "text" };
import rubric from "../plugins/pacer-design/rubric.md" with { type: "text" };
import { handlers } from "../plugins/pacer-design";
import { DESIGN_TOOLS } from "../plugins/pacer-design/manifest";
import { readFileSync } from "node:fs";
import { ATTACH_STALE_S } from "../src/canvas/attach";
import { UNVERIFIED_NO_RENDERER, UNVERIFIED_TRUNCATED } from "../src/canvas/check";
import { USAGE } from "../src/commands/canvas";
import { registerCanvasTools } from "../src/mcp/canvas-tools";

async function mcpToolNames(): Promise<string[]> {
  const server = new McpServer({ name: "t", version: "0" });
  registerCanvasTools(server, (async () => ({})) as never);
  const [ct, st] = InMemoryTransport.createLinkedPair();
  await server.connect(st);
  const client = new Client({ name: "t", version: "0" });
  await client.connect(ct);
  return (await client.listTools()).tools.map(t => t.name);
}
async function mcpTools(): Promise<Map<string, string[]>> {
  const server = new McpServer({ name: "t", version: "0" });
  registerCanvasTools(server, (async () => ({})) as never);
  const [ct, st] = InMemoryTransport.createLinkedPair();
  await server.connect(st);
  const client = new Client({ name: "t", version: "0" });
  await client.connect(ct);
  const tools = new Map((await client.listTools()).tools.map(t => [t.name, Object.keys(t.inputSchema.properties ?? {})] as const));
  for (const t of DESIGN_TOOLS) tools.set(`plugin__pacer-design__${t.name}`, Object.keys(t.properties));
  return tools;
}

/** The usage line split into its alternatives: "board set <id> ... [--title <t>]". */
const alternatives = USAGE.replace(/^usage: pacer canvas /, "").replace(/ \| -- <text>.*$/, "").split(" | ");
const spans = [...skill.matchAll(/`([^`]+)`/g)].map(m => m[1]!);

test("every `pacer canvas ...` line in the skill is a subcommand in the usage string, with only flags that subcommand takes", () => {
  const lines = spans.filter(s => s.startsWith("pacer canvas "));
  expect(lines.length).toBeGreaterThan(8);
  for (const line of lines) {
    const words = line.slice("pacer canvas ".length).split(/\s+/);
    const alt = alternatives.find(a => { const head = a.split(/\s+/); return words[0] === head[0] && (head[0] !== "board" || words[1] === head[1]); });
    expect(alt, line).toBeDefined();
    for (const flag of words.filter(w => w.startsWith("--"))) expect(alt!.includes(flag), `${flag} in ${line}`).toBe(true);
  }
});

test("every `pacer x pacer-design <command>` line names a tool of the plugin and only flags its input takes", () => {
  const lines = spans.filter(s => s.startsWith("pacer x "));
  expect(lines.length).toBeGreaterThan(1);
  for (const line of lines) {
    const [, , plugin, name, ...rest] = line.split(/\s+/);
    expect(plugin).toBe("pacer-design");
    const tool = DESIGN_TOOLS.find(t => t.name === name);
    expect(tool, line).toBeDefined();
    for (const flag of rest.filter(w => w.startsWith("--"))) expect(Object.keys(tool!.properties), line).toContain(flag.slice(2));
  }
});

test("every MCP tool the skill names exists: canvas tools as the server lists them, plugin tools as the manifest declares them", async () => {
  const canvas = new Set(await mcpToolNames());
  const plugin = new Set(DESIGN_TOOLS.map(t => `plugin__pacer-design__${t.name}`));
  const named = spans.filter(s => /^(canvas_|plugin__)[\w-]+$/.test(s));
  expect(named.length).toBeGreaterThan(8);
  for (const name of named) expect(canvas.has(name) || plugin.has(name), name).toBe(true);
  // Anything shaped like a tool name outside backticks is checked too.
  for (const name of skill.match(/\b(?:canvas_[a-z_]+|plugin__[\w-]+)\b/g) ?? []) expect(canvas.has(name) || plugin.has(name), name).toBe(true);
});

test("each canvas CLI line that has an MCP equivalent names it, and the skill does not promise plugin tools it cannot rely on", () => {
  for (const line of skill.split("\n").filter(l => /`pacer (canvas|x) /.test(l))) expect(line, line).toMatch(/MCP `(canvas_|plugin__)/);
  expect(skill).toMatch(/without (them|the plugin tools)|no plugin tools/i);
  expect(skill).toMatch(/tell the person|tell the planner/i);
});

test("the skill names no harness and stays under 32 KiB", () => {
  expect(skill).not.toMatch(/claude|codex|cursor|opencode|gemini|copilot/i);
  expect(new TextEncoder().encode(skill).length).toBeLessThan(32 * 1024);
});

test("the skill states its steps in the planned order", () => {
  const order = ["pacer canvas open", "pacer canvas attach", "system-read", "system-init", "variant-of", "system/tokens.css", "pacer canvas screenshot", "pacer canvas findings", "--status ready", "pacer canvas wait", "pacer canvas reply", "pacer canvas addressed"];
  let at = -1;
  for (const part of order) { const next = skill.indexOf(part, at + 1); expect(next, part).toBeGreaterThan(at); at = next; }
});

test("the rubric covers the eight areas, each with a pass question and a 1 to 5 score", () => {
  for (const area of ["Hierarchy", "Spacing rhythm", "Alignment", "Contrast and states", "Density", "Copy", "Consistency with the system", "Empty, loading and error states"]) {
    const section = rubric.split(/^## /m).find(s => s.startsWith(area));
    expect(section, area).toBeDefined();
    expect(section).toMatch(/Pass question:/);
    expect(section).toMatch(/1.*5/s);
  }
});

test("critique-rubric returns the rubric text and the result shape", async () => {
  const handler = handlers["mcpTool.call"] as unknown as (params: unknown, signal: AbortSignal, host: unknown) => Promise<{ content: { text: string }[]; isError: boolean }>;
  const reply = await handler({ name: "critique-rubric", input: {} }, new AbortController().signal, {});
  expect(reply.isError).toBe(false);
  const body = JSON.parse(reply.content[0]!.text) as { rubric: string; result: { scores: Record<string, string>; issues: { board: string; selector?: string; note: string }[] } };
  expect(body.rubric).toBe(rubric);
  expect(Object.keys(body.result)).toEqual(["scores", "issues"]);
});

test("every flag in the skill exists in the usage string, and the MCP arguments it names exist on the tool it names", async () => {
  for (const flag of new Set(skill.match(/`--[a-z-]+(?= |`)/g) ?? [])) expect(USAGE.includes(flag.slice(1)) || ["--json", "--help"].includes(flag.slice(1)) || DESIGN_TOOLS.some(t => flag.slice(3) in t.properties), flag).toBe(true);
  const tools = await mcpTools();
  for (const line of skill.split("\n")) {
    const named = [...line.matchAll(/MCP `([\w-]+)`(?: with `(\w+)`)?/g)];
    for (const [, tool, arg] of named) {
      expect(tools.has(tool!), tool).toBe(true);
      if (arg) expect(tools.get(tool!), `${arg} of ${tool}`).toContain(arg);
    }
  }
  // Every snake_case argument named anywhere belongs to some tool.
  const all = new Set([...tools.values()].flat());
  for (const [, arg] of skill.matchAll(/`([a-z]+_[a-z_]+)`/g)) if (!arg!.startsWith("canvas_") && arg !== "hand_over") expect(all.has(arg!), arg).toBe(true);
});

test("the skill states facts as the code has them: unverified findings block, the lease lapses at 60 s, the wait is shorter than its default", () => {
  const check = readFileSync(new URL("../src/canvas/check.ts", import.meta.url), "utf8");
  expect(check).toMatch(/rule: UNVERIFIED_RULE, severity: "block"/);
  for (const message of [UNVERIFIED_NO_RENDERER, UNVERIFIED_TRUNCATED]) expect(skill.includes(`"${message.replace("Not verified: ", "")}"`) || skill.includes(message.replace("Not verified: ", "")), message).toBe(true);
  expect(skill).toContain("are `block` findings");
  expect(skill).not.toMatch(/Not verified[^.]*`info`/);
  expect(ATTACH_STALE_S).toBe(60);
  expect(skill).toMatch(/lapses after 60 seconds/);
  expect(skill).toMatch(/--timeout 240/);
  expect(skill).toMatch(/pacer canvas boards <id>/);
});

test("the after-approval section names the person's build step and does not promise plugin tools to a delegated builder", () => {
  const section = skill.slice(skill.indexOf("### After approval"));
  expect(section).toContain("`pacer canvas build <id> <board>...`");
  expect(section).toMatch(/delegated and may hold no plugin tools/);
  expect(section).toMatch(/verify needs the planner or the person/);
  expect(section).not.toMatch(/the building agent (runs|calls) verify/i);
});

test("a wait loop has an exit when no board is waiting for the person, not only on approval", () => {
  const step7 = skill.slice(skill.indexOf("## 7."), skill.indexOf("## 8."));
  expect(step7).toMatch(/none of your boards is (still )?waiting for the person/);
  expect(step7).toMatch(/stop as in step 9/);
});
