// The design workflow of the bundled pacer-design plugin: its definitions validate, its prompts exist and name only real commands and tools,
// and the workflow frame lists it only while the person has turned Design on.
import { afterEach, expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { handlers } from "../plugins/pacer-design";
import { DESIGN_TOOLS, manifest } from "../plugins/pacer-design/manifest";
import { PAGES, PROMPTS, VARIANT_DEFINITIONS, pageAfter } from "../plugins/pacer-design/workflows";
import designYaml from "../plugins/pacer-design/workflows/design.yaml" with { type: "text" };
import critique from "../plugins/pacer-design/prompts/critique.md" with { type: "text" };
import { callOp } from "../src/api/ops";
import { USAGE } from "../src/commands/canvas";
import { KINDS } from "../src/config/strategy";
import { parseIndex } from "../src/canvas/schema";
import { taskCountsAsView } from "../src/canvas/views";
import { isCodeStep } from "../src/workflow/schema";
import { registerCanvasTools } from "../src/mcp/canvas-tools";
import { pluginRegistry, shutdownPlugins } from "../src/plugins";
import { installPlanner } from "../src/install";
import { manifestSchema } from "../src/plugins/protocol";
import { parseWorkflow } from "../src/workflow/parse";
import { promptPathsOf, syncPluginWorkflows } from "../src/workflow/plugin-sync";
import { isDefinitionDisabled, listDefinitions } from "../src/workflow/store";
import { validateWorkflow } from "../src/workflow/validate";
import { PACER } from "./install-helpers";
import { fakeCtx } from "./install-plugin-fixtures";

const HUMAN = { participant: "human" };
const codeOf = async (p: Promise<unknown>) => { try { await p; return "no error"; } catch (e) { return (e as { code?: string }).code ?? String(e); } };
const contexts: ReturnType<typeof fakeCtx>[] = [];
afterEach(async () => { await Promise.all(contexts.splice(0).map(ctx => shutdownPlugins(ctx))); });

function home() {
  const ctx = fakeCtx();
  contexts.push(ctx);
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders: {claude-code: {}, codex: {}}\n");
  return ctx;
}

const assertValid = (source: string) => {
  const { def, errors } = parseWorkflow(source);
  expect(errors).toEqual([]);
  expect(validateWorkflow(def!)).toEqual([]);
  return def!;
};

test("the template has the planned step ids and edges, and uses only the frame's step types", () => {
  const def = assertValid(designYaml);
  expect(def).toMatchObject({ id: "pacer-design/design", version: 2, entry: "system" });
  expect(Object.keys(def.steps)).toEqual(["system", "variants", "critique", "review", "revise", "done"]);
  expect(Object.values(def.steps).map(step => step.type)).toEqual(["agent", "fanout", "agent", "human", "agent", "end"]);
  expect(def.steps.system).toMatchObject({ kind: "docs", result: { required: ["project", "system"] } });
  expect(def.steps.variants).toMatchObject({ branches: ["a", "b"], join: "settled", each: { kind: "feature", result: { required: ["boards"] } } });
  expect(def.steps.critique).toMatchObject({ role: "reviewer", kind: "research", code: false, result: { required: ["scores", "issues"] } });
  expect(def.steps.revise).toMatchObject({ type: "agent", kind: "feature", prompt: "prompts/revise.md", review: "person" });
  // Choosing a variant, and accepting a revision, is the person's (P3-R33): the orchestrator is never asked.
  expect(def.steps.variants).toMatchObject({ each: { review: "person" } });
  expect(def.steps.review).toMatchObject({ decision: "must", question: { kind: "approve_revise", link: { canvas: "{{steps.system.result.project}}" } } });
  expect(def.edges.map(e => [e.from, e.to, e.when, e.maxLoops])).toEqual([
    ["system", "variants", undefined, undefined], ["variants", "critique", undefined, undefined], ["critique", "review", undefined, undefined],
    // The person's approve ends the run: no publish gate, no pull request of its own; the approved design is built from the run.
    ["review", "done", "result.answer == 'approve'", undefined], ["review", "revise", "result.answer == 'revise'", 5], ["revise", "review", undefined, 5],
  ]);
  // The frame learns no design word: kinds are the frame's own, agents are not named.
  for (const step of Object.values(def.steps)) if (step.type === "agent") expect((KINDS as readonly string[]).includes(step.kind ?? "research")).toBe(true);
  expect(designYaml).not.toMatch(/claude|codex|cursor|opencode|gemini|gpt/i);
});

test("the three variant counts are three definitions of one template, and each is a valid workflow with the same prompts", () => {
  expect(VARIANT_DEFINITIONS).toEqual({ 1: "design-single", 2: "design", 3: "design-three" });
  expect(Object.keys(manifest.contributes.workflow)).toEqual(Object.values(VARIANT_DEFINITIONS).sort((a, b) => (a === "design" ? -1 : b === "design" ? 1 : a.localeCompare(b))));
  const counts = PAGES.map(page => {
    const def = assertValid(page.source);
    expect(def.id).toBe(`pacer-design/${page.name}`);
    expect(def.version).toBe(page.version);
    const { branches } = def.steps.variants as { branches: string[] };
    for (const path of promptPathsOf(def)) expect(Object.keys(page.prompts), path).toContain(path);
    return [page.name, branches.length];
  });
  expect(counts).toEqual([["design", 2], ["design-single", 1], ["design-three", 3]]);
  // Only the id, title and branch list differ.
  const strip = (s: string) => s.replace(/^id: .*\n/m, "").replace(/^title: .*\n/m, "").replace(/branches: \[.*\]/, "branches: []");
  for (const page of PAGES) expect(strip(page.source)).toBe(strip(designYaml));
  expect(manifestSchema.parse(manifest).contributes.workflow).toBeDefined();
});

test("every prompt a step references exists, carries the data-marker rules, and none names an agent or model", () => {
  const referenced = new Set(PAGES.flatMap(page => promptPathsOf(assertValid(page.source))));
  expect([...referenced].sort()).toEqual(["prompts/critique.md", "prompts/revise.md", "prompts/system.md", "prompts/variant.md"]);
  expect(Object.keys(PROMPTS).sort()).toEqual([...referenced].sort());
  for (const [path, text] of Object.entries(PROMPTS)) {
    expect(text, path).toContain("Data-marker rule");
    expect(text, path).not.toMatch(/claude|codex|cursor|opencode|gemini|copilot|gpt|sonnet|opus|haiku/i);
  }
  expect(PROMPTS["prompts/variant.md"]).toContain("{{branch}}");
  expect(PROMPTS["prompts/system.md"]).toContain("{{brief}}");
});

// The same checks as the skill test, applied to the prompts.
async function mcpToolNames(): Promise<Set<string>> {
  const server = new McpServer({ name: "t", version: "0" });
  registerCanvasTools(server, (async () => ({})) as never);
  const [ct, st] = InMemoryTransport.createLinkedPair();
  await server.connect(st);
  const client = new Client({ name: "t", version: "0" });
  await client.connect(ct);
  const names = new Set((await client.listTools()).tools.map(t => t.name));
  for (const t of DESIGN_TOOLS) names.add(`plugin__pacer-design__${t.name}`);
  return names;
}
const alternatives = USAGE.replace(/^usage: pacer canvas /, "").replace(/ \| -- <text>.*$/, "").split(" | ");

test("the prompts name only canvas subcommands, flags, plugin tools and MCP tools that exist", async () => {
  const tools = await mcpToolNames();
  for (const [path, text] of Object.entries(PROMPTS)) {
    const spans = [...text.matchAll(/`([^`]+)`/g)].map(m => m[1]!);
    for (const line of spans.filter(s => s.startsWith("pacer canvas "))) {
      const words = line.slice("pacer canvas ".length).split(/\s+/);
      const alt = alternatives.find(a => { const head = a.split(/\s+/); return words[0] === head[0] && (head[0] !== "board" || words[1] === head[1]); });
      expect(alt, `${path}: ${line}`).toBeDefined();
      for (const flag of words.filter(w => w.startsWith("--"))) expect(alt!.includes(flag), `${path}: ${flag} in ${line}`).toBe(true);
    }
    for (const line of spans.filter(s => s.startsWith("pacer x "))) {
      const [, , plugin, name, ...rest] = line.split(/\s+/);
      expect(plugin).toBe("pacer-design");
      const tool = DESIGN_TOOLS.find(t => t.name === name);
      expect(tool, `${path}: ${line}`).toBeDefined();
      for (const flag of rest.filter(w => w.startsWith("--"))) expect(Object.keys(tool!.properties), `${path}: ${line}`).toContain(flag.slice(2));
    }
    for (const name of text.match(/\b(?:canvas_[a-z_]+|plugin__[\w-]+)\b/g) ?? []) expect(tools.has(name), `${path}: ${name}`).toBe(true);
    // Never an unfenced `pacer` command the CLI does not have.
    for (const line of spans.filter(s => /^pacer (?!canvas |x |step )/.test(s))) throw new Error(`${path}: unexpected command ${line}`);
  }
});

test("the critique prompt forbids editing boards, and no prompt requires a plugin tool without a fallback", () => {
  expect(critique).toContain("You never edit a board");
  expect(PROMPTS["prompts/critique.md"]).toMatch(/Only the person adds comment threads/);
  for (const path of ["prompts/system.md", "prompts/critique.md", "prompts/variant.md"]) expect(PROMPTS[path], path).toMatch(/without (that tool|the (design )?plugin tools)|Without the design plugin tools|Without that tool/i);
});

test("a prompt page chain reaches every definition once and then ends", () => {
  const seen: string[] = [];
  for (let after: string | undefined; ;) {
    const resolved = pageAfter(after);
    if (!resolved) break;
    seen.push(resolved.page.name);
    after = resolved.next;
    if (!after) break;
  }
  expect(seen).toEqual(["design", "design-single", "design-three"]);
  expect(pageAfter("nope@1")).toBeUndefined();
});

test("the plugin handler serves the pages", async () => {
  const handler = handlers["workflow.definitions"] as unknown as (params: unknown) => Promise<{ workflows: { name: string }[]; next?: string }>;
  expect(await handler({})).toMatchObject({ workflows: [{ name: "design" }], next: "design-single@2" });
  expect(await handler({ after: "design-three@2" })).toMatchObject({ workflows: [{ name: "design-three" }] });
});

test("the frame lists and starts the definitions only while Design is on", async () => {
  const ctx = home();
  await installPlanner({ ctx, pacerArgv: PACER }, "codex");
  await syncPluginWorkflows(ctx, "pacer-design");
  const ids = () => listDefinitions(ctx).filter(d => d.id.startsWith("pacer-design/"));
  // Off in a fresh home: nothing live, nothing startable.
  expect(ids().filter(d => !d.disabled)).toEqual([]);
  // Nothing was ever stored while Design is off, so a start finds no such workflow.
  expect(ids()).toEqual([]);
  expect(await codeOf(callOp(ctx, "run.start", { workflow: "pacer-design/design@2", repo: ctx.home, brief: "x" }, HUMAN))).toBe("not_found");

  await callOp(ctx, "canvas.kind.enable", { kind: "design" }, HUMAN);
  await syncPluginWorkflows(ctx, "pacer-design");
  expect(ids().map(d => `${d.id}@${d.version}`).sort()).toEqual(["pacer-design/design-single@2", "pacer-design/design-three@2", "pacer-design/design@2"]);
  for (const d of ids()) { expect(d.disabled, d.id).toBe(false); expect(d.origin).toBe(`plugin:pacer-design@${manifest.version}`); }

  await callOp(ctx, "canvas.kind.disable", { kind: "design" }, HUMAN);
  expect(isDefinitionDisabled(ctx, "pacer-design/design@2")).toBe(true);
  // The definition exists but the plugin gate refuses the start.
  expect(await codeOf(callOp(ctx, "run.start", { workflow: "pacer-design/design@2", repo: ctx.home, brief: "x" }, HUMAN))).toBe("not_allowed");
  expect(pluginRegistry(ctx).list(ctx).find(p => p.id === "pacer-design")).toMatchObject({ enabled: false });
});

test("I1: variant boards are not linked to each other: the prompt has no --variant-of, and the canvas refuses a link to a board outside the index", () => {
  expect(PROMPTS["prompts/variant.md"]).not.toMatch(/variant-of|variant_of|variantOf/);
  const index = (board: object) => ({ v: 1, name: "S", boards: [{ id: "home-b", file: "home-b.html", title: "B", x: 0, y: 0, w: 1, h: 1, status: "draft", ...board }] });
  // What a branch that follows an instruction to link to branch a's board would write: its own index has no home-a.
  expect(parseIndex(JSON.stringify(index({ variantOf: "home-a" }))).ok).toBe(false);
  expect(parseIndex(JSON.stringify(index({}))).ok).toBe(true);
});

test("P3-R33: variants are code steps that wait unmerged for the person; the run publishes nothing, its design is built from the run", () => {
  for (const page of PAGES) {
    const def = assertValid(page.source);
    const variants = def.steps.variants as { each: Parameters<typeof isCodeStep>[0] };
    expect(isCodeStep(variants.each)).toBe(true);
    expect(def.steps.approve_publish).toBeUndefined();
    expect(def.steps.open_pr).toBeUndefined();
    expect(Object.values(def.steps).some(step => step.type === "human" && (step as { approves?: string }).approves === "publish")).toBe(false);
  }
  expect(PROMPTS["prompts/open-pr.md"]).toBeUndefined();
});

test("the join of the variants is settled, and the critique and revise prompts read what it reports", () => {
  for (const page of PAGES) expect(assertValid(page.source).steps.variants).toMatchObject({ join: "settled" });
  expect(PROMPTS["prompts/critique.md"]).toContain("failedBranches");
  // A variant the person rejected is their decision: the critique neither critiques it nor calls it missing.
  expect(PROMPTS["prompts/critique.md"]).toMatch(/except those of a branch in `rejectedBranches`/);
  expect(PROMPTS["prompts/critique.md"]).toMatch(/do not report that branch as missing or failed/);
  expect(PROMPTS["prompts/critique.md"]).not.toMatch(/replies on critique threads|different agent from every author/);
  expect(PROMPTS["prompts/variant.md"]).toMatch(/resume this same task/);
  expect(PROMPTS["prompts/revise.md"]).toContain("{{steps.review.result}}");
  expect(PROMPTS["prompts/revise.md"]).toMatch(/run.s branch/);
});

test("B1: a home that synced the released 7-step design@1 gets the 5-step design@2 on its next sync; a run started on v1 keeps v1", async () => {
  const { addDefinition, getDefinition, insertRun } = await import("../src/workflow/store");
  const { parseWorkflow } = await import("../src/workflow/parse");
  const v1 = await Bun.file(join(import.meta.dir, "fixtures/design/design-v1.yaml")).text();
  const ctx = home();
  await installPlanner({ ctx, pacerArgv: PACER }, "codex");
  await callOp(ctx, "canvas.kind.enable", { kind: "design" }, HUMAN);
  // What a home that ran the released plugin holds: design@1 with the publish gate, and a run still on it.
  const { def: old } = parseWorkflow(v1);
  addDefinition(ctx, old!, v1, { origin: "plugin:pacer-design@0.1.0" });
  const pinned = insertRun(ctx, { workflow: "pacer-design/design", version: 1, repo: ctx.home, brief: "B", title: "Old run" });
  await syncPluginWorkflows(ctx, "pacer-design");
  const latest = getDefinition(ctx, "pacer-design/design")!;
  expect(latest.version).toBe(2);
  expect(Object.keys(latest.steps)).toEqual(["system", "variants", "critique", "review", "revise", "done"]);
  // The run started on v1 still reads its own definition.
  expect(pinned.version).toBe(1);
  expect(Object.keys(getDefinition(ctx, "pacer-design/design@1")!.steps)).toContain("open_pr");
});
