import {expect, test} from "bun:test";
import {Database} from "bun:sqlite";
import {execFileSync} from "node:child_process";
import {existsSync, mkdtempSync, writeFileSync} from "node:fs";
import {tmpdir} from "node:os";
import {join} from "node:path";
import {callOp} from "../src/api/ops";
import {toApiError} from "../src/api/errors";
import {assistantDatabase} from "../src/assistant/store";
import {TOOL_LINE_NAMES} from "../src/assistant/tool-lines";
import {fakeCtx} from "./helpers";

let binary: string;
/** Cargo never leaves a `target/` in the worktree: the project's own target dir, else a temporary one. */
const cargoEnv = () => ({ ...process.env, CARGO_TARGET_DIR: process.env.CARGO_TARGET_DIR ?? join(tmpdir(), "pacer-native-as") });
function driver() {
  if (!binary) {
    execFileSync("cargo", ["build", "-q", "-p", "pacer-server", "--example", "config_ops_diff", "--locked"], { env: cargoEnv() });
    const metadata = JSON.parse(execFileSync("cargo", ["metadata", "--no-deps", "--format-version", "1", "--locked"], { env: cargoEnv() }).toString());
    binary = join(metadata.target_directory, "debug/examples/config_ops_diff");
  }
  return binary;
}

const NOW = 1_700_000_000;
const TASK = "t-20231114-010203-abcd";
const STRATEGY = 'accounts:\n  claude: {kind: claude}\n  ep: {kind: endpoint, usage: unmetered, connection: {api: openai-compatible, base_url: "http://127.0.0.1:1/v1", key: none, models: [{id: m1, name: Model One, context: 1000, output: 100, tools: true}, {id: m2, context: 1000, output: 100, tools: false}]}}\n  bare: {kind: endpoint, usage: unmetered}\n  local: {kind: endpoint, usage: unmetered, model: local/x, connection: {api: openai-compatible, base_url: "http://127.0.0.1:2/v1", key: none, models: [{id: lx, context: 10, output: 5, tools: true}]}}\nplanner: claude-code#claude\nrunners: {"opencode#ep": {model: pacer-ep/m2}}\nrouting: [{default: [opencode#ep]}]\n';
const CARD = {id: "card-1", op: "dispatch.retry", params: {id: TASK, expect_rev: 1, note: "x\u0007 é ✓ \u2028"}, title: "Retry", summary: "s", editable: [{name: "note", label: "Note", value: "x"}], why: "because", state: "stale", result: "old", href: "#/tasks/x"};
// Array-index keys come first after JSON.parse; the stored text keeps the original order.
const CARDS = `[${JSON.stringify(CARD)},{"id":"card-2","op":"navigate","params":{"b":1,"2":true,"1":null},"title":"Go","summary":"","editable":[],"why":"","state":"pending"}]`;

const db = (home: string) => assistantDatabase(fakeCtx({pacerHome: home, home}));
const strategy = (home: string) => writeFileSync(join(home, "strategy.yaml"), STRATEGY);
const settings = (account: string | null, limits = '{"turnsPerDay":3}', retention = '{"conversations":200,"days":30}', backend: string | null = null) => (home: string) =>
  db(home).query("INSERT INTO assistant_settings(id,runner,account,backend,limits,retention,rev) VALUES(1,'opencode#ep',?,?,?,?,4)").run(account, backend, limits, retention);
const model = (home: string) => db(home).run("UPDATE assistant_settings SET model='m2'");
/** Where a chat runs: recorded, from before that (its newest turn says), and an unknown backend. */
const homes = (home: string) => db(home).exec("UPDATE assistant_conversations SET account='other',backend='executor' WHERE id IN ('c-a','c-f'); UPDATE assistant_conversations SET backend='x' WHERE id='c-b'");
function history(home: string) {
  db(home).exec(`
    INSERT INTO assistant_conversations(id,title,created_at,updated_at) VALUES('c-a','Alpha',1699990000,1699999000.5),('c-b','Beta',1699000000,1699500000),('c-old','Old',1690000000,1690000000);
    INSERT INTO assistant_turns(id,conversation_id,seq,at,question,answer,state,error,account,scope,cards,citations) VALUES
      ('turn-1','c-a',1,1699999000.5,'How?','Like ${TASK}.','done',NULL,'ep','{"kind":"dispatch","days":7}','${CARDS.replaceAll("'", "''")}','[{"label":"${TASK}","href":"#/tasks/${TASK}"}]'),
      ('turn-2','c-a',2,1699999100,'Next',NULL,'running',NULL,NULL,'{"kind":"task","id":"${TASK}"}','[]','[]'),
      ('turn-3','c-b',1,1699500000,'Old?',NULL,'error','boom','ep','{"repo":"/r","kind":"repo"}','[]','[]');
    INSERT INTO assistant_usage VALUES('turn-1','c-a',1699999000.5,'ep',100,50,10,NULL,'measured'),('turn-2','c-a',1699999100,NULL,0,0,NULL,NULL,'unknown'),('turn-x','c-gone',1699990000,'ep',5,6,NULL,7,'partial');
    INSERT INTO tasks(id,rev,state,created_at,updated_at,record,archived) VALUES('${TASK}',3,'done',1,1,'{"id":"${TASK}","rev":3,"state":"done","brief":{"goal":"Fix the flaky test"}}',0);
    UPDATE assistant_conversations SET context='{"estimated":false,"max":1000000,"used":568}' WHERE id='c-a';
    UPDATE assistant_conversations SET context='{"used":2.5,"max":10.5,"estimated":true}' WHERE id='c-b';
  `);
}
/** A conversation with journal items stored, a turn from before items existed that names every tool, and a running turn. */
function journal(home: string) {
  const d = db(home);
  const calls = [...TOOL_LINE_NAMES, "constructor", "weird \u00a0\u2028 name\t\u0007\ufeff\u0085x", "x".repeat(100), "\u{1F600}".repeat(90)].map(name => ({name, ok: true}));
  d.query("INSERT INTO assistant_conversations(id,title,created_at,updated_at) VALUES('c-j','Journal',1699990000,1699999500)").run();
  const turn = d.query("INSERT INTO assistant_turns(id,conversation_id,seq,at,question,answer,state,error,account,scope,tool_calls) VALUES(?,?,?,?,?,?,?,NULL,'ep','{\"kind\":\"dispatch\",\"days\":7}',?)");
  turn.run("turn-j1", "c-j", 1, 1699999000, "Stored?", "Yes ✓", "done", "[]");
  turn.run("turn-j2", "c-j", 2, 1699999100, "Before?", null, "cancelled", JSON.stringify([...calls, {nope: 1}, null, 7, {name: 5}]));
  turn.run("turn-j3", "c-j", 3, 1699999200, "Running?", null, "running", JSON.stringify([{name: "snapshot"}]));
  const item = d.query("INSERT INTO assistant_items(id,turn_id,seq,body) VALUES(?,?,?,?)");
  const body = (id: string, seq: number, over: object) => JSON.stringify({id, turnId: "turn-j1", seq, rev: 2, ...over});
  item.run("turn-j1:a", "turn-j1", 3, body("turn-j1:a", 3, {kind: "answer", text: "Yes ✓", state: "done"}));
  item.run("turn-j1:q", "turn-j1", 1, body("turn-j1:q", 1, {kind: "question", text: "Stored?"}));
  item.run("turn-j1:t1", "turn-j1", 2, body("turn-j1:t1", 2, {kind: "tool", name: "snapshot", category: "read", verb: "Read", target: "status", state: "done", ms: 12.5, output: "{\"2\":1,\"1\":2}", truncated: false}));
}
const all = (...steps: ((home: string) => void)[]) => (home: string) => { for (const step of steps) step(home); };

function dump(home: string) {
  const path = join(home, "state/tasks.db");
  if (!existsSync(path)) return null;
  // Read-only handles cannot open a closed WAL database without its -shm file.
  const sqlite = new Database(path);
  try {
    const tables = ["assistant_settings", "assistant_conversations", "assistant_turns", "assistant_items", "assistant_usage"];
    return Object.fromEntries(tables.map(t => [t, sqlite.query(`SELECT * FROM ${t} ORDER BY rowid`).all()]));
  } finally { sqlite.close(); }
}

type Case = [op: string, params: unknown, setup?: (home: string) => void, env?: Record<string, string>];

/** A random id (`conv-` or `turn-` and twelve characters) becomes its order of appearance, so two runs compare. */
const sameIds = (value: unknown) => {
  const seen = new Map<string, string>();
  return JSON.parse(JSON.stringify(value).replace(/(conv|turn)-[0-9a-f]{8}-[0-9a-f]{3}/g, id => { if (!seen.has(id)) seen.set(id, `${id.split("-")[0]}-#${seen.size}`); return seen.get(id)!; }));
};
async function compare([op, params, setup, env = {}]: Case, normalise = (value: unknown) => value) {
  const rs = mkdtempSync(join(tmpdir(), "native-as-")), ts = mkdtempSync(join(tmpdir(), "native-as-"));
  setup?.(rs); setup?.(ts);
  const ctx = fakeCtx({pacerHome: ts, home: ts, now: NOW, env});
  let expected: unknown;
  try { expected = {result: await callOp(ctx, op, params)}; } catch (error) { expected = {error: toApiError(error)}; }
  const input = `${JSON.stringify({op, params, home: rs, now: NOW, env})}\n`;
  const actual = JSON.parse(execFileSync(driver(), [], {input}).toString());
  const label = `${op} ${JSON.stringify(params)} ${JSON.stringify(env)}`;
  expect(normalise(actual), `${label} actual=${JSON.stringify(actual)} expected=${JSON.stringify(expected)}`).toEqual(normalise(expected));
  expect(JSON.stringify(normalise(actual)), `${label}: bytes`).toBe(JSON.stringify(normalise(expected)));
  expect(normalise(dump(rs)), `${label}: tables`).toEqual(normalise(dump(ts)));
}

async function forwarded([op, params, setup, env = {}]: Case) {
  const rs = mkdtempSync(join(tmpdir(), "native-as-"));
  setup?.(rs);
  const input = `${JSON.stringify({op, params, home: rs, now: NOW, env})}\n`;
  expect(JSON.parse(execFileSync(driver(), [], {input}).toString()), `${op} ${JSON.stringify(params)}`).toEqual({forwarded: true});
}

const base = {runner: null, account: null, expect_rev: 1};

test("native assistant settings, history and cards match TypeScript results, errors and tables", async () => {
  const cases: Case[] = [
    ["assistant.settings.get", {}],
    ["assistant.settings.get", null],
    ["assistant.settings.get", {extra: 1}, settings("ep", '{"deadlineMs":5000.0,"maxInputTokens":1000,"x":1}')],
    ["assistant.settings.get", []],
    ["assistant.settings.set", base],
    ["assistant.settings.set", {...base, limits: {}, retention: {days: 7}}],
    ["assistant.settings.set", {...base, runner: "opencode#ep", account: "ep", limits: {maxOutputTokens: 100, turnsPerDay: 1000}}, strategy],
    ["assistant.settings.set", {...base, account: "local"}, strategy],
    ["assistant.settings.set", {...base, account: "bare"}, strategy],
    ["assistant.settings.set", {...base, account: "claude"}, strategy],
    ["assistant.settings.set", {...base, account: "missing"}, strategy],
    ["assistant.settings.set", {...base, expect_rev: 4, retention: {conversations: 1}}, settings("ep")],
    ["assistant.settings.set", {...base, expect_rev: 3}, settings("ep")],
    ["assistant.settings.set", {...base, expect_rev: 2}],
    ["assistant.settings.set", {}],
    ["assistant.settings.set", {runner: 1, account: true, expect_rev: 1.5, limits: [], retention: null}],
    ["assistant.settings.set", {...base, expect_rev: -1e300, limits: {maxInputTokens: 1e300, maxToolRounds: -1e300, turnsPerDay: "x", deadlineMs: null}}],
    ["assistant.settings.set", {runner: "", account: "a".repeat(65), expect_rev: 0}],
    // `backend` is additive: a valid value is stored, anything else is one zod issue, absent keeps the stored choice.
    ["assistant.settings.set", {...base, backend: "pacer"}, strategy],
    ["assistant.settings.set", {...base, backend: "executor"}, strategy],
    ["assistant.settings.set", {...base, backend: "x"}, strategy],
    ["assistant.settings.set", {...base, backend: 5}, strategy],
    ["assistant.settings.set", {...base, backend: null}, strategy],
    ["assistant.settings.set", "x"],
    // A partial save keeps every other limit, and the model stays with the account, backend and runner it was chosen for.
    ["assistant.settings.set", {...base, runner: "opencode#ep", account: "ep", expect_rev: 4, limits: {maxToolRounds: 2}, retention: {days: 9}}, all(strategy, settings("ep", '{"turnsPerDay":3,"deadlineMs":5000}', '{"conversations":20,"days":3}'), model)],
    ["assistant.settings.set", {...base, account: "ep", expect_rev: 4}, all(strategy, settings("ep"), model)],
    ["assistant.settings.set", {...base, runner: "opencode#ep", account: "local", expect_rev: 4}, all(strategy, settings("ep"), model)],
    ["assistant.settings.set", {...base, runner: "opencode#ep", account: "ep", model: null, expect_rev: 4}, all(strategy, settings("ep"), model)],
    ["assistant.settings.get", {}, all(settings("ep"), model)],
    ["assistant.status", {}, all(settings("gone"), strategy, model)],
    // A save of some fields leaves where the assistant runs alone.
    ["assistant.settings.set", {expect_rev: 4, limits: {turnsPerDay: 9}}, all(strategy, settings("ep"), model)],
    ["assistant.settings.set", {expect_rev: 4, limits: {turnsPerDay: 9}}, all(strategy, settings("gone"), model)],
    ["assistant.settings.set", {expect_rev: 3, limits: {turnsPerDay: 9}}, all(strategy, settings("ep"), model)],
    ["assistant.settings.set", {expect_rev: 4, limits: {turnsPerDay: 9}}, settings("claude", "{}", "{}", "executor")],
    ["assistant.settings.set", {expect_rev: 4, model: null}, all(strategy, settings("ep"), model)],
    ["assistant.settings.set", {expect_rev: 4, runner: null}, all(strategy, settings("ep"), model)],
    ["assistant.settings.set", {expect_rev: 4, runner: null}, all(strategy, settings("bare"), model)],
    ["assistant.settings.set", {expect_rev: 4, account: "local"}, all(strategy, settings("ep"), model)],
    ["assistant.settings.set", {expect_rev: 4, account: null}, all(strategy, settings("ep"), model)],
    ["assistant.conversation", {id: "c-f"}, all(forkable, (home: string) => { db(home).run("UPDATE assistant_conversations SET summary='So far',summary_upto=1 WHERE id='c-f'"); })],
    ["assistant.settings.set", {...base, model: ""}],
    ["assistant.settings.set", {...base, model: "m".repeat(101), backend: "x"}],
    ["assistant.settings.set", {...base, model: 5}],
    ["assistant.settings.get", {}, settings("ep", '{"turnsPerDay":3}', '{"conversations":200,"days":30}', "executor")],
    ["assistant.settings.get", {}, settings("ep", '{"turnsPerDay":3}', '{"conversations":200,"days":30}', "garbage")],
    ["assistant.status", {}],
    ["assistant.status", {}, all(settings(null), history)],
    ["assistant.status", {}, all(settings("gone"), strategy, history)],
    // An account without a connection has no pacer row, so no capabilities.
    ["assistant.status", {}, all(settings("bare"), strategy, history)],
    ["assistant.status", {x: 1}],
    ["assistant.conversations", {}, history],
    ["assistant.conversations", {}, all(history, homes)],
    ["assistant.conversations", {before: 1699999000.5, limit: 1}, history],
    ["assistant.conversations", {before: 1e300}, all(settings(null, "{}", '{"conversations":1}'), history)],
    ["assistant.conversations", {before: "x", limit: 0}],
    ["assistant.conversations", {limit: 101.5}],
    ["assistant.conversation", {id: "c-a"}, history],
    ["assistant.conversation", {id: "c-b"}, history],
    ["assistant.conversation", {id: "nope"}, history],
    // A stored figure that does not validate reads as none; one past the window reads as full.
    ...['not json', '{"used":-1,"max":10}', '{"used":1,"max":0}', '{"used":1,"max":1e12}', '{"used":"1","max":10}', 'null', '{"used":50,"max":10}', '{"used":0.5,"max":1e8}', '{"used":0,"max":0.3}', '{"used":0.2,"max":0.5}'].map(value =>
      ["assistant.conversation", {id: "c-a"}, all(history, (home: string) => db(home).query("UPDATE assistant_conversations SET context=? WHERE id='c-a'").run(value))] as [string, unknown, (home: string) => void]),
    ["assistant.conversation", {id: ""}],
    ["assistant.turn", {turnId: "turn-1"}, history],
    ["assistant.turn", {turnId: "turn-3"}, history],
    ["assistant.turn", {turnId: "nope"}, history],
    ["assistant.turn", {turnId: "\u{1F600}".repeat(129)}],
    ["assistant.conversation", {id: "c-j"}, journal],
    ["assistant.turn", {turnId: "turn-j1"}, journal],
    ["assistant.turn", {turnId: "turn-j2"}, journal],
    ["assistant.turn", {turnId: "turn-j3"}, journal],
    ["assistant.delete", {id: "c-j"}, all(history, journal)],
    ["assistant.delete", {}, all(history, journal)],
    ["assistant.conversations", {}, all(settings(null, "{}", '{"conversations":1}'), history, journal)],
    ["assistant.delete", {id: "c-a"}, history],
    ["assistant.delete", {id: "nope"}, history],
    ["assistant.delete", {}, history],
    ["assistant.delete", {id: null}],
    ["assistant.card.record", {turnId: "turn-1", cardId: "card-1", state: "done", result: "Retried ✓"}, history],
    ["assistant.card.record", {turnId: "turn-1", cardId: "card-2", state: "dismissed"}, history],
    ["assistant.card.record", {turnId: "turn-1", cardId: "card-9", state: "failed"}, history],
    ["assistant.card.record", {turnId: "nope", cardId: "card-1", state: "stale"}, history],
    ["assistant.card.record", {turnId: "turn-1", cardId: "card-1", state: "x", result: "a".repeat(501)}],
    // A refresh redraws the card from the task, so only its params are checked here; the core answers the rest.
    ["assistant.card.refresh", {turnId: 1}],
    ["assistant.card.refresh", {turnId: "turn-1", cardId: "x".repeat(129)}],
    // Caller policy refuses before the params are read.
    ["assistant.settings.get", [], undefined, {PACER_ROLE: "executor"}],
    ["assistant.delete", {}, history, {PACER_ENFORCEMENT_TOKEN: "x", PACER_ROLE: "executor"}],
  ];
  for (const item of cases) await compare(item);
}, 600_000);

/** A conversation to fork: open cards with their proposal items, a link card, a settled one, a failed one, a running turn, and a turn from before items existed. */
function forkable(home: string) {
  const d = db(home);
  d.query("INSERT INTO assistant_conversations(id,title,created_at,updated_at,backend_session) VALUES('c-f','Fork me \u{1F600} é',1699990000,1699999500,'{\"handle\":\"h\",\"account\":\"ep\",\"backend\":\"pacer\"}'),('c-g','Other',1699990000,1699999000,NULL)").run();
  const turn = d.query("INSERT INTO assistant_turns(id,conversation_id,seq,at,question,answer,state,error,account,scope,cards,citations,tool_calls) VALUES(?,?,?,?,?,?,?,NULL,'ep','{\"kind\":\"dispatch\",\"days\":7}',?,'[]',?)");
  const card = (id: string, state: string) => ({...CARD, id, state});
  turn.run("turn-f1", "c-f", 1, 1699999000, "One", "A1", "done", JSON.stringify([card("card-1", "pending"), card("card-2", "stale"), {...card("card-6", "pending"), op: "navigate", params: {to: "tasks"}, href: "#/tasks"}]), "[]");
  turn.run("turn-f2", "c-f", 2, 1699999100, "Two", "A2", "done", JSON.stringify([card("card-3", "done"), card("card-4", "failed"), card("card-5", "dismissed")]), "[]");
  turn.run("turn-f3", "c-f", 3, 1699999200, "Three", null, "cancelled", "[]", JSON.stringify([{name: "snapshot"}]));
  turn.run("turn-f4", "c-f", 4, 1699999300, "Four", null, "running", "[]", "[]");
  turn.run("turn-g1", "c-g", 1, 1699999000, "Other", "A", "done", "[]", "[]");
  const item = d.query("INSERT INTO assistant_items(id,turn_id,seq,body) VALUES(?,?,?,?)");
  const body = (turnId: string, id: string, seq: number, over: object) => JSON.stringify({id, turnId, seq, rev: 2, ...over});
  for (const [t, cards] of [["turn-f1", ["card-1", "card-2", "card-6"]], ["turn-f2", ["card-3", "card-4", "card-5"]]] as const) {
    item.run(`${t}:q`, t, 1, body(t, `${t}:q`, 1, {kind: "question", text: "Q"}));
    cards.forEach((c, i) => item.run(`${t}:p${i}`, t, 2 + i, body(t, `${t}:p${i}`, 2 + i, {kind: "proposal", cardId: c})));
    item.run(`${t}:a`, t, 9, body(t, `${t}:a`, 9, {kind: "answer", text: "Yes ✓ é", state: "done"}));
  }
  item.run("turn-f4:q", "turn-f4", 1, body("turn-f4", "turn-f4:q", 1, {kind: "question", text: "Four"}));
}

test("native assistant.fork matches TypeScript results, errors and tables, apart from the random ids", async () => {
  const cases: Case[] = [
    ["assistant.fork", {id: "c-f"}, forkable],
    ["assistant.fork", {id: "c-f", uptoTurnId: "turn-f2"}, forkable],
    ["assistant.fork", {id: "c-f", uptoTurnId: "turn-f1"}, forkable],
    ["assistant.fork", {id: "c-f", uptoTurnId: "turn-f4"}, forkable],
    ["assistant.fork", {id: "c-f", uptoTurnId: "turn-g1"}, forkable],
    ["assistant.fork", {id: "c-f", uptoTurnId: "nope"}, forkable],
    ["assistant.fork", {id: "nope"}, forkable],
    ["assistant.fork", {id: "c-a"}, history],
    ["assistant.fork", {id: "c-j"}, all(history, journal)],
    // The summary stands in for turns 1 and 2, or (a seeded chat) for none; the context figure stays behind.
    ...[["turn-f1", 2], ["turn-f2", 2], [undefined, 2], ["turn-f1", 0]].map(([uptoTurnId, upto]) => ["assistant.fork", {id: "c-f", uptoTurnId},
      all(forkable, (home: string) => db(home).query("UPDATE assistant_conversations SET summary='So far ✓',summary_upto=?,context='{\"used\":1,\"max\":2}' WHERE id='c-f'").run(upto as number))] as Case),
    ["assistant.fork", {id: "c-f"}, all(forkable, homes)],
    ["assistant.fork", {}],
    ["assistant.fork", {id: "", uptoTurnId: 1}],
    ["assistant.fork", {id: "c-f", uptoTurnId: ""}, forkable],
    ["assistant.fork", {id: "c-f"}, forkable, {PACER_ROLE: "executor"}],
    ["assistant.conversations", {}, all(history, forkable)],
  ];
  for (const item of cases) await compare(item, sameIds);
}, 600_000);

test("native assistant leaves cached-status admission and TypeScript-only inputs to the core", async () => {
  const unusable = settings("ep", '{"turnsPerDay":0}');
  const cases: Case[] = [
    // A pacer-backend status depends on the core's plugin registry (native binary present or not).
    ["assistant.status", {}, all(settings("ep"), strategy, history)],
    ["assistant.status", {}, all(settings("ep", "{}"), strategy, history)],
    ["assistant.status", {}, settings("ep")],
    // Candidates and an executor backend's admission need the core's plugins and ask-mode check.
    ["assistant.candidates", {}],
    ["assistant.candidates", {}, strategy],
    ["assistant.status", {}, all(settings("ep", '{"turnsPerDay":3}', '{"conversations":200,"days":30}', "executor"), strategy, history)],
    ["assistant.settings.set", {...base, account: "ep"}],
    // Which accounts an agent CLI can drive is the core's to say.
    ["assistant.settings.set", {...base, account: "claude", backend: "executor"}, strategy],
    ["assistant.settings.set", {...base, account: "ep", backend: "executor"}, strategy],
    // Which models an account offers is the core's to say.
    ["assistant.settings.set", {...base, account: "ep", model: "m1"}, strategy],
    ["assistant.settings.set", {...base, model: "m1"}],
    ["assistant.settings.set", {...base, account: "claude", expect_rev: 4}, all(settings("ep", "{}", "{}", "executor"), strategy)],
    ["assistant.settings.set", {runner: null, expect_rev: 4}, all(settings("ep", "{}", "{}", "executor"), strategy)],
    ["assistant.settings.set", {model: "m1", expect_rev: 4}, all(settings("ep"), strategy)],
    ["assistant.settings.get", {}, unusable],
    ["assistant.settings.set", base, unusable],
    ["assistant.conversations", {}, unusable],
    ["assistant.status", {}, unusable],
    ["assistant.turn", {turnId: "turn-1"}, history, {PACER_WORK_GRANT: "pwg_x"}],
    // A refresh redraws the card's rows and question in the core's words, whatever the card or the task.
    ["assistant.card.refresh", {turnId: "turn-1", cardId: "card-1"}, history],
    ["assistant.card.refresh", {turnId: "turn-1", cardId: "card-2"}, history],
    ["assistant.card.refresh", {turnId: "turn-1", cardId: "card-9"}, history],
    ["assistant.card.refresh", {turnId: "nope", cardId: "card-1"}, history],
    ["assistant.card.refresh", {turnId: "turn-1", cardId: "card-1"}, all(history, home => db(home).run("UPDATE tasks SET record=json_remove(record,'$.brief')"))],
  ];
  for (const item of cases) await forwarded(item);
  // The forwarded TypeScript reference reports the schema failure itself.
  const home = mkdtempSync(join(tmpdir(), "native-as-"));
  unusable(home);
  await expect(callOp(fakeCtx({pacerHome: home, home, now: NOW, env: {}}), "assistant.settings.get", {})).rejects.toThrow();
  // assistant.tool needs a live turn's tool context in the core, and assistant.selftest its agent CLI.
  // assistant.ask and assistant.cancel are covered by test/native-assistant-turn-parity.test.ts.
  for (const op of ["assistant.tool", "assistant.selftest"]) {
    expect(() => execFileSync(driver(), [], {input: `${JSON.stringify({op, params: {turnId: "turn-1", name: "snapshot", params: {}}, home, now: NOW})}\n`, stdio: ["pipe", "pipe", "ignore"]}), op).toThrow();
  }
});
