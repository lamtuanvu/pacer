// Builds the validation corpus and the TypeScript oracle's answers for it. Every case is a
// workflow source text; the expected side is what `workflow.validate` (through callOp, the real
// operation) returns, plus the definition `workflow.add` would store. The Rust crate replays
// the same sources and must produce the same text. Usage from the repository root:
//   bun run crates/workflow/tests/oracle/corpus.ts [--check]
// The output is crates/workflow/tests/fixtures/validation-corpus.json. --check regenerates in
// memory and fails if the stored file is stale against the TypeScript validator.
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { parse as parseYaml } from "yaml";
import { fakeCtx } from "../../../../test/helpers";
import { callOp } from "../../../../src/api/ops";
import { parseWorkflow } from "../../../../src/workflow/parse";

type Json = null | boolean | number | string | Json[] | { [k: string]: Json };
const target = join(import.meta.dir, "../fixtures/validation-corpus.json");

const SEED = `
id: t/seed
version: 2
title: Seed
inputs: { brief: string }
policy:
  budget: { orchestrator_turns: 5, message_turns: 3 }
  replan: { auto: 1, then: ask }
steps:
  start: { type: agent, kind: research, difficulty: simple, code: false, needs: [browser], prompt: "Go {{brief}}", result: { required: [a] } }
  plan: { type: agent, role: orchestrator, prompt: p.md, result: evidence }
  ask: { type: human, decision: auto, question: { text: Pick, kind: single, options: [a, b] } }
  ok: { type: human, approves: publish, question: { text: Publish?, kind: yes_no } }
  fan:
    type: fanout
    branches: [one, two]
    each: { type: agent, kind: tests, prompt: q.md }
    join: { quorum: 2 }
  pick: { type: choose_workflow, from: [a/b] }
  gen:
    type: generate
    role: orchestrator
    prompt: g.md
    limits: { step_types: [agent, human], max_steps: 9, max_depth: 2, kinds: [feature], require_after: { "kind in [feature]": reviewer }, require_last: { kind: tests } }
    approval: must
    retries: 1
  done: { type: end }
edges:
  - [start, plan]
  - [plan, ask, "result.ok == true and not brief == 'x'"]
  - [ask, ok]
  - [ok, fan]
  - from: fan
    to: pick
  - [pick, gen]
  - [gen, done]
  - [ask, start, "result.n in [1, 2]", { max_loops: 2 }]
`;

const MINIMAL = `
id: t/min
version: 1
steps:
  a: { type: agent, kind: research, prompt: x }
  b: { type: end }
edges:
  - [a, b]
`;

type Patch = { path: (string | number)[]; op: "set" | "del" | "zz"; value?: Json };
type Case = { name: string; source: string; base?: string; patch?: Patch };

const cases: Case[] = [];
const add = (name: string, source: string) => cases.push({ name, source });

// Hand-written cases: shapes, YAML forms and every structural rule.
add("minimal", MINIMAL);
add("seed", SEED);
add("empty", "");
add("blank", "   \n");
add("source too long", "x".repeat(262145));
add("scalar", "hello");
add("list", "- a\n- b\n");
add("null doc", "null");
add("bad yaml", "a: [1, 2\n");
add("bad yaml 2", "a: b: c\n");
add("tab indent", "id: x\n\tversion: 1\n");
add("duplicate key", "id: a\nid: b\nversion: 1\nsteps: {}\nedges: []\n");
add("duplicate step", "id: a\nversion: 1\nsteps:\n  s: {type: end}\n  s: {type: end}\nedges: []\n");
add("json form", JSON.stringify(parseYaml(MINIMAL)));
add("anchors", "id: t/a\nversion: 1\nsteps:\n  a: &s { type: agent, kind: research, prompt: x }\n  b: { type: end }\nedges:\n  - [a, b]\nextra: *s\n");
add("multi doc", "id: a\n---\nid: b\n");
add("comments", "# top\nid: t/c # c\nversion: 1\nsteps:\n  a: { type: agent, kind: research, prompt: x } # s\n  b: { type: end }\nedges: [[a, b]]\n");
add("no steps", "id: t/n\nversion: 1\nsteps: {}\nedges: []\n");
add("steps list", "id: t/n\nversion: 1\nsteps: []\nedges: []\n");
add("steps null", "id: t/n\nversion: 1\nsteps: null\nedges: []\n");
add("edges map", "id: t/n\nversion: 1\nsteps: { a: { type: end } }\nedges: {}\n");
add("no edges key", "id: t/n\nversion: 1\nsteps: { a: { type: end } }\n");
add("no id", "version: 1\nsteps: { a: { type: end } }\nedges: []\n");
add("float version", "id: t/n\nversion: 1.5\nsteps: { a: { type: end } }\nedges: []\n");
add("exp version", "id: t/n\nversion: 1e1\nsteps: { a: { type: end } }\nedges: []\n");
add("hex version", "id: t/n\nversion: 0x10\nsteps: { a: { type: end } }\nedges: []\n");
add("huge version", "id: t/n\nversion: 9007199254740993\nsteps: { a: { type: end } }\nedges: []\n");
add("neg version", "id: t/n\nversion: -3\nsteps: { a: { type: end } }\nedges: []\n");
add("string version", "id: t/n\nversion: '1'\nsteps: { a: { type: end } }\nedges: []\n");
add("entry unknown", "id: t/n\nversion: 1\nentry: nope\nsteps: { a: { type: end } }\nedges: []\n");
add("entry empty", "id: t/n\nversion: 1\nentry: ''\nsteps: { a: { type: end } }\nedges: []\n");
add("entry not first", "id: t/n\nversion: 1\nentry: b\nsteps:\n  a: { type: agent, kind: research, prompt: x }\n  b: { type: end }\nedges:\n  - [a, b]\n");
add("unknown top key", "id: t/n\nversion: 1\nzz: 1\nsteps: { a: { type: end } }\nedges: []\n");
add("bad step type", "id: t/n\nversion: 1\nsteps: { a: { type: nope } }\nedges: []\n");
add("step no type", "id: t/n\nversion: 1\nsteps: { a: { kind: x } }\nedges: []\n");
add("step scalar", "id: t/n\nversion: 1\nsteps: { a: 5 }\nedges: []\n");
add("step id long", `id: t/n\nversion: 1\nsteps:\n  ${"a".repeat(49)}: { type: end }\nedges: []\n`);
add("step id chars", "id: t/n\nversion: 1\nsteps:\n  'a b': { type: end }\n  'é': { type: end }\nedges: []\n");
add("three errors", "id: t/n\nversion: 1\nsteps:\n  a: { type: agent, prompt: x }\n  b: { type: end }\nedges:\n  - [a, nope]\n  - [a, b, 'result.x ==']\n");
add("unknown kind", "id: t/n\nversion: 1\nsteps:\n  a: { type: agent, kind: wizardry, prompt: x }\n  b: { type: end }\nedges:\n  - [a, b]\n");
add("kinds all", "id: t/n\nversion: 1\nsteps:\n  a: { type: agent, kind: boilerplate, prompt: x }\n  b: { type: end }\nedges:\n  - [a, b]\n");
add("fan unknown kind", "id: t/n\nversion: 1\nsteps:\n  a: { type: fanout, branches: [x], each: { type: agent, kind: nope, prompt: p }, join: all }\n  b: { type: end }\nedges:\n  - [a, b]\n");
add("gen unknown kind", "id: t/n\nversion: 1\nsteps:\n  a: { type: generate, prompt: p, limits: { step_types: [agent], max_steps: 3, kinds: [nope, feature] } }\n  b: { type: end }\nedges:\n  - [a, b]\n");
add("back edge no loops", "id: t/n\nversion: 1\nsteps:\n  a: { type: agent, kind: research, prompt: x }\n  b: { type: agent, kind: research, prompt: x }\n  c: { type: end }\nedges:\n  - [a, b]\n  - [b, a]\n  - [b, c]\n");
add("back edge loops", "id: t/n\nversion: 1\nsteps:\n  a: { type: agent, kind: research, prompt: x }\n  b: { type: agent, kind: research, prompt: x }\n  c: { type: end }\nedges:\n  - [a, b]\n  - [b, a, '', { max_loops: 2 }]\n  - [b, c]\n");
add("back edge loops camel", "id: t/n\nversion: 1\nsteps:\n  a: { type: agent, kind: research, prompt: x }\n  b: { type: agent, kind: research, prompt: x }\n  c: { type: end }\nedges:\n  - [a, b]\n  - { from: b, to: a, maxLoops: 3 }\n  - [b, c, 'result.x']\n");
add("self loop", "id: t/n\nversion: 1\nsteps:\n  a: { type: agent, kind: research, prompt: x }\n  c: { type: end }\nedges:\n  - [a, a]\n  - [a, c]\n");
add("loop unreachable", "id: t/n\nversion: 1\nsteps:\n  a: { type: end }\n  x: { type: agent, kind: research, prompt: x }\n  y: { type: agent, kind: research, prompt: x }\nedges:\n  - [x, y]\n  - [y, x]\n");
add("max_loops zero", "id: t/n\nversion: 1\nsteps:\n  a: { type: agent, kind: research, prompt: x }\n  c: { type: end }\nedges:\n  - [a, a, '', { max_loops: 0 }]\n  - [a, c]\n");
add("max_loops both", "id: t/n\nversion: 1\nsteps:\n  a: { type: agent, kind: research, prompt: x }\n  c: { type: end }\nedges:\n  - { from: a, to: a, max_loops: 2, maxLoops: 3 }\n  - [a, c]\n");
add("tuple only options", "id: t/n\nversion: 1\nsteps:\n  a: { type: agent, kind: research, prompt: x }\n  c: { type: end }\nedges:\n  - [a, c, { max_loops: 2 }]\n");
add("tuple short", "id: t/n\nversion: 1\nsteps:\n  a: { type: end }\nedges:\n  - [a]\n  - []\n  - 5\n  - null\n  - [a, a, 5]\n  - [a, a, true, 3]\n");
add("tuple long", "id: t/n\nversion: 1\nsteps:\n  a: { type: agent, kind: research, prompt: x }\n  c: { type: end }\nedges:\n  - [a, c, 'result.ok', { max_loops: 1 }, extra]\n");
add("no end", "id: t/n\nversion: 1\nsteps:\n  a: { type: agent, kind: research, prompt: x }\n  b: { type: agent, kind: research, prompt: x }\nedges:\n  - [a, b]\n");
add("end unreachable", "id: t/n\nversion: 1\nsteps:\n  a: { type: agent, kind: research, prompt: x }\n  b: { type: end }\nedges: []\n");
add("no outgoing", "id: t/n\nversion: 1\nsteps:\n  a: { type: agent, kind: research, prompt: x }\n  b: { type: agent, kind: research, prompt: x }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("choose zero out", "id: t/n\nversion: 1\nsteps:\n  a: { type: choose_workflow }\n  c: { type: end }\nedges: []\n");
add("choose two out", "id: t/n\nversion: 1\nsteps:\n  a: { type: choose_workflow }\n  c: { type: end }\n  d: { type: end }\nedges:\n  - [a, c]\n  - [a, d]\n");
add("fan dup branch", "id: t/n\nversion: 1\nsteps:\n  a: { type: fanout, branches: [x, x], each: { type: agent, kind: tests, prompt: p }, join: all }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("fan long branch", `id: t/n\nversion: 1\nsteps:\n  a: { type: fanout, branches: ["${"b".repeat(49)}"], each: { type: agent, kind: tests, prompt: p }, join: any }\n  c: { type: end }\nedges:\n  - [a, c]\n`);
add("fan quorum over", "id: t/n\nversion: 1\nsteps:\n  a: { type: fanout, branches: [x, y], each: { type: agent, kind: tests, prompt: p }, join: { quorum: 3 } }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("fan quorum zero", "id: t/n\nversion: 1\nsteps:\n  a: { type: fanout, branches: [x, y], each: { type: agent, kind: tests, prompt: p }, join: { quorum: 0 } }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("fan join bad", "id: t/n\nversion: 1\nsteps:\n  a: { type: fanout, branches: [x], each: { type: agent, kind: tests, prompt: p }, join: some }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("fan settled", "id: t/n\nversion: 1\nsteps:\n  a: { type: fanout, branches: [x, y], each: { type: agent, kind: tests, prompt: p }, join: settled }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("question link canvas", "id: t/n\nversion: 1\nsteps:\n  h: { type: human, question: { text: t, kind: approve_revise, link: { canvas: '{{steps.s.result.project}}' } } }\n  c: { type: end }\nedges:\n  - [h, c]\n");
add("question link extra", "id: t/n\nversion: 1\nsteps:\n  h: { type: human, question: { text: t, kind: single, link: { canvas: x, extra: 1 } } }\n  c: { type: end }\nedges:\n  - [h, c]\n");
add("question link empty", "id: t/n\nversion: 1\nsteps:\n  h: { type: human, question: { text: t, kind: single, link: {} } }\n  c: { type: end }\nedges:\n  - [h, c]\n");
add("question link long", `id: t/n\nversion: 1\nsteps:\n  h: { type: human, question: { text: t, kind: single, link: { canvas: "${"c".repeat(257)}" } } }\n  c: { type: end }\nedges:\n  - [h, c]\n`);
add("question link blank", "id: t/n\nversion: 1\nsteps:\n  h: { type: human, question: { text: t, kind: single, link: { canvas: '' } } }\n  c: { type: end }\nedges:\n  - [h, c]\n");
add("fan each role", "id: t/n\nversion: 1\nsteps:\n  a: { type: fanout, branches: [x], each: { type: agent, role: reviewer, kind: tests, prompt: p }, join: all }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("fan each human", "id: t/n\nversion: 1\nsteps:\n  a: { type: fanout, branches: [x], each: { type: human }, join: all }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("approves auto", "id: t/n\nversion: 1\nsteps:\n  a: { type: human, decision: auto, approves: publish, question: { text: t, kind: single } }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("approves bad kind", "id: t/n\nversion: 1\nsteps:\n  a: { type: human, approves: publish, question: { text: t, kind: text } }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("approves other", "id: t/n\nversion: 1\nsteps:\n  a: { type: human, approves: merge, question: { text: t, kind: yes_no } }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("interactive bad", "id: t/n\nversion: 1\nsteps:\n  a: { type: agent, kind: research, interactive: true, prompt: x }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("interactive ok", "id: t/n\nversion: 1\nsteps:\n  a: { type: agent, role: orchestrator, interactive: true, prompt: x }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("interactive false", "id: t/n\nversion: 1\nsteps:\n  a: { type: agent, kind: research, interactive: false, prompt: x }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("agent no kind", "id: t/n\nversion: 1\nsteps:\n  a: { type: agent, prompt: x }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("agent bad role", "id: t/n\nversion: 1\nsteps:\n  a: { type: agent, role: boss, prompt: x }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("agent empty kind", "id: t/n\nversion: 1\nsteps:\n  a: { type: agent, kind: '', prompt: x }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("agent needs empty", "id: t/n\nversion: 1\nsteps:\n  a: { type: agent, kind: research, needs: [], prompt: x }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("agent needs bad", "id: t/n\nversion: 1\nsteps:\n  a: { type: agent, kind: research, needs: [browser, vr], prompt: x }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("result bad", "id: t/n\nversion: 1\nsteps:\n  a: { type: agent, kind: research, prompt: x, result: other }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("result extra", "id: t/n\nversion: 1\nsteps:\n  a: { type: agent, kind: research, prompt: x, result: { required: [a], more: 1 } }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("result required bad", "id: t/n\nversion: 1\nsteps:\n  a: { type: agent, kind: research, prompt: x, result: { required: [1] } }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("end extra", "id: t/n\nversion: 1\nsteps:\n  a: { type: end, prompt: x }\nedges: []\n");
add("policy bad", "id: t/n\nversion: 1\npolicy: { replan: sometimes, budget: { orchestrator_turns: 0 }, extra: 1 }\nsteps: { a: { type: end } }\nedges: []\n");
add("policy replan obj", "id: t/n\nversion: 1\npolicy: { replan: { auto: -1, then: stop } }\nsteps: { a: { type: end } }\nedges: []\n");
add("policy replan ask", "id: t/n\nversion: 1\npolicy: { replan: ask }\nsteps: { a: { type: end } }\nedges: []\n");
add("inputs bad", "id: t/n\nversion: 1\ninputs: { brief: number, x: string }\nsteps: { a: { type: end } }\nedges: []\n");
add("inputs list", "id: t/n\nversion: 1\ninputs: [brief]\nsteps: { a: { type: end } }\nedges: []\n");
add("title empty", "id: t/n\nversion: 1\ntitle: ''\nsteps: { a: { type: end } }\nedges: []\n");
add("generate bad limits", "id: t/n\nversion: 1\nsteps:\n  a: { type: generate, prompt: p, limits: { step_types: [], max_steps: 0, max_depth: 0, require_after: { x: boss }, require_last: {} }, approval: maybe, retries: -1 }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("generate no limits", "id: t/n\nversion: 1\nsteps:\n  a: { type: generate, prompt: p }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("generate role bad", "id: t/n\nversion: 1\nsteps:\n  a: { type: generate, role: reviewer, prompt: p, limits: { step_types: [generate], max_steps: 2 } }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("choose from bad", "id: t/n\nversion: 1\nsteps:\n  a: { type: choose_workflow, from: [''] }\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("budget estimate", "id: t/n\nversion: 1\nsteps:\n  a: { type: fanout, branches: [" + Array.from({ length: 40 }, (_, i) => `b${i}`).join(", ") + "], each: { type: agent, kind: tests, prompt: p }, join: all }\n  c: { type: end }\nedges:\n  - [a, c]\n  - [c, a, '', { max_loops: 30 }]\n");
add("unicode strings", "id: 'türkçe/é'\nversion: 1\ntitle: '🙂 emoji'\nsteps:\n  a: { type: agent, kind: research, prompt: 'p 🙂' }\n  c: { type: end }\nedges:\n  - [a, c, \"result.x == 'é🙂'\"]\n");
add("block scalars", "id: t/n\nversion: 1\nsteps:\n  a:\n    type: agent\n    kind: research\n    prompt: |\n      line one\n      line two\n  c: { type: end }\nedges:\n  - [a, c]\n");
add("merge keys", "id: t/n\nversion: 1\nsteps:\n  a: &b { type: agent, kind: research, prompt: x }\n  d:\n    <<: *b\n    prompt: y\n  c: { type: end }\nedges:\n  - [a, d]\n  - [d, c]\n");
add("int keys", "id: t/n\nversion: 1\nsteps:\n  1: { type: agent, kind: research, prompt: x }\n  2: { type: end }\nedges:\n  - [1, 2]\n");
add("bool null scalars", "id: t/n\nversion: 1\ntitle: true\nsteps: { a: { type: end } }\nedges: []\nentry: null\n");
add("special floats", "id: t/n\nversion: .inf\nsteps: { a: { type: end } }\nedges: []\n");
add("tag", "id: !!str t/n\nversion: !!int 1\nsteps: { a: { type: end } }\nedges: []\n");
add("octal", "id: t/n\nversion: 0o3\nsteps: { a: { type: end } }\nedges: []\n");
add("yes no", "id: t/n\nversion: 1\ntitle: yes\nsteps: { a: { type: end } }\nedges: []\n");

// The condition grammar through an edge `when`.
const CONDITIONS = [
  "result.ok", "result.ok == true", "result.ok != false", "not result.ok", "not not result.ok",
  "result.n < 3", "result.n <= 3", "result.n > 3", "result.n >= 3", "result.n == -2", "result.n == 1.25",
  "result.a == 'x' and result.b == \"y\"", "result.a == 'x' or result.b", "result.a and result.b or result.c",
  "(result.a or result.b) and not (result.c)", "result.k in ['a', 'b']", "result.k in []", "result.k in [1, 'a', true]",
  "brief == 'go'", "brief.x", "result", "result.a.b.c", "result.length", "result.items.length > 2",
  "true", "false", "true == false", "'a' < 'b'", "[1] == [1]", "1 in [1]", "result.a in result.b",
  "", " ", "result.", "result..a", "result.1", "foo", "foo.bar", "result.x ==", "== 1", "result.x = 1",
  "result.x === 1", "result.x ! 1", "result.x == 'open", "result.x == \"open", "(result.x", "result.x)", "()",
  "[1, 2", "result.x in [1,,2]", "result.x in [1 2]", "result.x in [", "result.x and", "and result.x", "not",
  "result.x == 1 2", "result.x == 1 and", "result.x @ 1", "result.x == 1.", "result.x == -", "result.x == .5",
  "result.x == 1e3", "result.x == 01", "result.A_b1", "Result.x", "brief.", "résumé", "result.x == é", "tab\tresult",
  "result.x == 'a' 'b'", "result.x < < 1", "in [1]", "result.x in in [1]", "not (", "(((result.x)))", "result.x == (1)",
  "result.x == [1, [2]]", "a b", "result.x\nand result.y", "result.x == 'a\nb'", "\u00a0result.x", "result.x == 'é' and ☺",
];
CONDITIONS.forEach((when, i) => {
  add(`when ${i}`, JSON.stringify({
    id: "t/cond", version: 1,
    steps: { a: { type: "agent", kind: "research", prompt: "x" }, c: { type: "end" } },
    edges: [{ from: "a", to: "c", when }],
  }));
});

// Mutations of two small valid documents: every node replaced by a few wrong-typed values,
// removed, and every object given an unknown key.
const REPLACEMENTS: Record<string, Json[]> = {
  string: [null, "", 7, [], "x y"],
  number: [null, 0, -1, 1.5, "1", true],
  boolean: [null, "true", 1],
  object: [null, "", 5, []],
  array: [null, "", 5, {}, []],
};
function kindOf(v: Json): string {
  return Array.isArray(v) ? "array" : v === null ? "object" : typeof v;
}
function clone<T>(v: T): T {
  return JSON.parse(JSON.stringify(v));
}
// The patch semantics the Rust replay implements: `set` replaces the node, `del` removes the member
// (or array element), `zz` adds the member zz: 1 to the object at the path.
function applyPatch(base: Json, patch: Patch): Json {
  const doc = clone(base);
  let cur: any = doc;
  const walk = patch.op === "zz" ? patch.path : patch.path.slice(0, -1);
  for (const seg of walk) cur = cur[seg];
  const last = patch.path[patch.path.length - 1]!;
  if (patch.op === "zz") cur.zz = 1;
  else if (patch.op === "set") cur[last] = patch.value;
  else if (Array.isArray(cur)) cur.splice(last as number, 1);
  else delete cur[last];
  return doc;
}
function mutate(base: Json, label: string, baseName: string): void {
  const seen = new Set<string>();
  const emit = (name: string, patch: Patch) => {
    const source = JSON.stringify(applyPatch(base, patch));
    if (seen.has(source)) return;
    seen.add(source);
    cases.push({ name: `${label}: ${name}`, source, base: baseName, patch });
  };
  const walk = (node: Json, path: (string | number)[]) => {
    if (path.length > 0) {
      for (const value of REPLACEMENTS[kindOf(node)] ?? []) {
        emit(`${path.join(".")} = ${JSON.stringify(value)}`, { path, op: "set", value });
      }
      emit(`${path.join(".")} removed`, { path, op: "del" });
    }
    if (node !== null && typeof node === "object" && !Array.isArray(node)) emit(`${path.join(".") || "(top)"} + zz`, { path, op: "zz" });
    if (Array.isArray(node)) node.forEach((child, i) => walk(child, [...path, i]));
    else if (node !== null && typeof node === "object") for (const [k, child] of Object.entries(node)) walk(child, [...path, k]);
  };
  walk(base, []);
}
const BASES: Record<string, Json> = { min: parseYaml(MINIMAL) as Json, seed: parseYaml(SEED) as Json };
mutate(BASES.min!, "min", "min");
mutate(BASES.seed!, "seed", "seed");

type Row = { name: string; source: string; errors: { path: string; message: string }[]; def: string | null; refused: { code: string; message: string } | null };

async function main() {
  const home = mkdtempSync(join(tmpdir(), "pacer-corpus-"));
  const rows: Row[] = [];
  try {
    const ctx = fakeCtx({ home, pacerHome: join(home, ".pacer") });
    for (const { name, source } of cases) {
      try {
        const reply = (await callOp(ctx, "workflow.validate", { source })) as { ok: boolean; errors: { path: string; message: string }[] };
        const parsed = parseWorkflow(source);
        rows.push({ name, source, errors: reply.errors, def: reply.ok && parsed.def ? JSON.stringify(parsed.def) : null, refused: null });
      } catch (e) {
        const err = e as { code?: string; message: string };
        rows.push({ name, source, errors: [], def: null, refused: { code: err.code ?? "internal", message: err.message } });
      }
    }
  } finally {
    rmSync(home, { recursive: true, force: true });
  }
  const out = {
    bases: Object.fromEntries(Object.entries(BASES).map(([k, v]) => [k, JSON.stringify(v)])),
    cases: rows.map((r, i) => {
      const c = cases[i]!;
      const row = c.patch ? { b: c.base, p: c.patch } : { n: r.name, s: r.source };
      return { ...row, e: r.errors.map(e => [e.path, e.message]), ...(r.def === null ? {} : { d: r.def }), ...(r.refused ? { x: [r.refused.code, r.refused.message] } : {}) };
    }),
  };
  const text = `${JSON.stringify(out)}\n`;
  if (process.argv.includes("--check")) {
    if (readFileSync(target, "utf8") !== text) {
      console.error("validation corpus is stale against the TypeScript validator; regenerate it");
      process.exit(1);
    }
    console.log(`corpus matches the TypeScript validator (${rows.length} cases)`);
  } else {
    writeFileSync(target, text);
    const ok = rows.filter(r => r.errors.length === 0).length;
    console.log(`wrote ${target}: ${rows.length} cases, ${ok} valid, ${text.length} bytes`);
  }
}
await main();
