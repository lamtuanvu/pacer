import { afterAll, beforeAll, expect, spyOn, test } from "bun:test";
import { appendFileSync, mkdirSync, readFileSync, realpathSync, statSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { liveSnapshot as tsSnapshot, eventsSince, V3_CURSOR_BASE } from "../src/api/events";
import { handleV3 } from "../src/api/http";
import { publish } from "../src/link/publish";
import { appendOutbox } from "../src/link/store";
import { latestPath } from "../src/link/paths";
import { consolePath, outboxPath } from "../src/link/paths";
import { createTask, updateTask, taskDatabase } from "../src/tasks/store";
import { insertMessage } from "../src/messaging/store";
import { updateState } from "../src/discovery/state";
import { listAgentSessions, type StoredAgentSession } from "../src/session/agents";
import { writeJsonAtomic } from "../src/fsutil";
import { taskData } from "../src/link/pump";
import { toBudget } from "../src/link/budget";
import { OUTBOX_KEEP, OUTBOX_MAX_BYTES, OUTBOX_ROTATE_LINES } from "../src/link/store";
import { capacityFixture, record } from "./read-model-helpers";
import { snapshotTasks } from "../src/api/read-model/tasks";
import pkg from "../package.json";
import { buildRustProbe, rustSnapshot, rustRequest, closeRustProbe, readModelCtx as fakeCtx } from "./read-model-rust-helpers";
import { buildExecutors } from "../src/api/read-model/capacity";
import { loadStrategy } from "../src/config/strategy";
import type { Ctx } from "../src/types";

beforeAll(buildRustProbe, 600_000);
afterAll(closeRustProbe);

test("snapshot golden covers populated state, errors and boundaries", () => {
  const contents = JSON.parse(readFileSync(golden, "utf8"));
  for (const key of ["populated", "warming", "failedStatus", "cachedStatus", "taskWindow"]) {
    expect(contents).toHaveProperty(key);
  }
});

test("event golden covers retention, and cursor limits", () => {
  const contents = JSON.parse(readFileSync(golden, "utf8"));
  for (const key of ["retention", "oversizedOutbox", "cursorBounds"]) {
    expect(contents).toHaveProperty(key);
  }
});

test("SSE polls an external writer and stops after cancellation", async () => {
  const started: unknown[] = [];
  const cleared: unknown[] = [];
  const start = globalThis.setInterval;
  const stop = globalThis.clearInterval;
  const startSpy = spyOn(globalThis, "setInterval").mockImplementation(((...args: Parameters<typeof setInterval>) => {
    const handle = start(...args);
    started.push(handle);
    return handle;
  }) as typeof setInterval);
  const stopSpy = spyOn(globalThis, "clearInterval").mockImplementation(((handle: Parameters<typeof clearInterval>[0]) => {
    cleared.push(handle);
    return stop(handle);
  }) as typeof clearInterval);
  try {
  const ctx = fakeCtx();
  const response = await handleV3(new Request("http://127.0.0.1/v3/events?since=0"), { getCtx: () => ctx, tailMs: 20 });
  const reader = response.body!.getReader();
  expect(new TextDecoder().decode((await reader.read()).value)).toBe(": connected\n\n");
  mkdirSync(join(ctx.pacerHome, "link"), { recursive: true, mode: 0o700 });
  writeFileSync(outboxPath(ctx), JSON.stringify({ seq: 1, at: ctx.now, envelope: { type: "config", data: { area: "config", at: ctx.now } } }) + "\n", { mode: 0o600 });
  const frame = await Promise.race([reader.read(), Bun.sleep(1000).then(() => { throw Error("external writer poll timed out"); })]);
  expect(new TextDecoder().decode(frame.value)).toBe(`id: ${V3_CURSOR_BASE + 1}\nevent: config\ndata: {"area":"config","at":${ctx.now}}\n\n`);
  await reader.cancel();
  appendFileSync(outboxPath(ctx), JSON.stringify({ seq: 2, at: ctx.now, envelope: { type: "config", data: { area: "config", at: ctx.now } } }) + "\n");
  await expect(reader.closed).resolves.toBeUndefined();
  expect(started.length).toBeGreaterThanOrEqual(2);
  expect(started.every(handle => cleared.includes(handle))).toBe(true);
  } finally {
    startSpy.mockRestore();
    stopSpy.mockRestore();
  }
});

test("SSE sends the 15-second keepalive and cancellation closes its stream", async () => {
  const ctx = fakeCtx();
  const response = await handleV3(new Request("http://127.0.0.1/v3/events?since=0"), { getCtx: () => ctx, tailMs: 30_000 });
  const reader = response.body!.getReader();
  expect(new TextDecoder().decode((await reader.read()).value)).toBe(": connected\n\n");
  const frame = await Promise.race([reader.read(), Bun.sleep(16_000).then(() => { throw Error("keepalive timed out"); })]);
  expect(new TextDecoder().decode(frame.value)).toBe(": keepalive\n\n");
  await reader.cancel();
}, 20_000);

test("outbox retention enforces both entry and byte limits", () => {
  const ctx = fakeCtx();
  appendOutbox(ctx, Array.from({ length: OUTBOX_ROTATE_LINES + 1 }, (_, i) => ({ seq: i + 1, at: ctx.now, envelope: { type: "config" as const, data: { area: "config", at: ctx.now, padding: "x".repeat(1100) } as never } })));
  const lines = readFileSync(outboxPath(ctx), "utf8").trimEnd().split("\n");
  expect(lines.length).toBeLessThan(OUTBOX_KEEP);
  expect(statSync(outboxPath(ctx)).size).toBeLessThanOrEqual(OUTBOX_MAX_BYTES);
  expect(JSON.parse(lines.at(-1)!).seq).toBe(OUTBOX_ROTATE_LINES + 1);
});

test("oversized outbox entry is retained by the existing TS writer", () => {
  const ctx = fakeCtx();
  appendOutbox(ctx, [{ seq: 1, at: ctx.now, envelope: { type: "alert", data: { key: "large", level: "info", title: "x".repeat(OUTBOX_MAX_BYTES), body: "", at: ctx.now } } }]);
  expect(readFileSync(outboxPath(ctx), "utf8").trimEnd().split("\n")).toHaveLength(1);
  expect(statSync(outboxPath(ctx)).size).toBeGreaterThan(OUTBOX_MAX_BYTES);
});

// Golden files are the serialized TS wire contract. Replace only process, platform,
// temporary-home and random identifiers and the package version; preserve every other field and ordering.
const golden = join(import.meta.dir, "fixtures", "read-model", "ts-golden.json");
const normalize = (value: unknown, home: string, ids: string[]): unknown => {
  let json = JSON.stringify(value);
  const homes = [...new Set([home, realpathSync(home)])].sort((a, b) => b.length - a.length);
  for (const path of homes) json = json.replaceAll(path, "$HOME");
  json = json.replaceAll(home.split("/").at(-1)!, "FIXTURE_HOME");
  json = json.replace(/local:[0-9a-f]{12}/g, "local:FIXTURE");
  ids.forEach((id, i) => { json = json.replaceAll(id, `TASK_${i + 1}`); });
  json = json.replace(/m-\d{14}-[0-9a-f]{8}/g, "MESSAGE_ID");
  // The package version changes with every release; the golden must not pin it.
  json = json.replaceAll(JSON.stringify(pkg.version), '"PACER_VERSION"');
  const parsed = JSON.parse(json) as { snapshot?: { service?: Record<string, unknown>; machine?: Record<string, unknown>; console?: Record<string, unknown> } };
  const snapshots = Array.isArray(parsed) ? parsed : [parsed];
  for (const row of snapshots) {
    const s = row?.snapshot;
    if (s?.service) { s.service.pid = 0; s.service.startedAt = 0; }
    if (s?.machine) { s.machine.os = "PLATFORM"; s.machine.arch = "ARCH"; }
    if (s?.console) s.console.pid = 0;
  }
  return parsed;
};

async function checkedSnapshot(ctx: Ctx, options: Parameters<typeof tsSnapshot>[1] = {}) {
  const expected = await tsSnapshot(ctx, options);
  const actual = await rustSnapshot(ctx, expected, options);
  expect(JSON.stringify(normalize(actual, ctx.home, []))).toBe(JSON.stringify(normalize(expected, ctx.home, [])));
  return expected;
}
const liveSnapshot = (ctx: Ctx, options: Parameters<typeof tsSnapshot>[1] = {}) => checkedSnapshot(ctx, options) as ReturnType<typeof tsSnapshot>;
test("golden normalization replaces symlinked and canonical home paths", () => {
  const ctx = fakeCtx();
  const alias = join(ctx.home, "alias");
  symlinkSync(ctx.home, alias);
  expect(normalize([join(alias, "file"), join(realpathSync(alias), "file")], alias, [])).toEqual([
    "$HOME/file", "$HOME/file",
  ]);
});


const status = async (ctx: ReturnType<typeof fakeCtx>) => ({ generatedAt: ctx.now, strategy: "default", planner: "codex", mode: "normal", disabled: false, calendarPace: false, providers: [], executors: { ranked: [], excluded: [] } }) as never;

test("TS full read-model and event/cursor golden over isolated fixture homes", async () => {
  const previousTz = process.env.TZ;
  process.env.TZ = "Asia/Ho_Chi_Minh";
  try {
  const ctx = fakeCtx({ which: () => null, readOnly: true });
  const ids: string[] = [];
  const empty = normalize(await liveSnapshot(ctx, { status }), ctx.home, ids);

  // Old-release transport state is an input to the current read model. The richer
  // task and message state comes from SQLite, not from this legacy JSON file.
  mkdirSync(join(ctx.pacerHome, "link"), { recursive: true });
  writeJsonAtomic(latestPath(ctx), { v: 1, seq: 7, at: ctx.now - 20,
    mode: { mode: "paused", previous: "normal", strategy: "old-release", at: ctx.now - 20 },
    budget: null, tasks: [], alerts: [{ key: "legacy", level: "warn", title: "Old release", body: "upgrade", at: ctx.now - 20 }], console: null });
  const task = createTask(ctx, { brief: { goal: "Review the read model. Then reply", repo: ctx.home }, kind: "feature", requestedExecutor: null, timeoutS: 60 });
  ids.push(task.id);
  updateTask(ctx, task.id, row => { row.queue = { reason: "paused", since: ctx.now, position: 1 }; });
  insertMessage(ctx, { taskId: task.id, rootId: `task:${task.id}`, from: `task:${task.id}`, to: "human", kind: "question", body: "Which path?", replyTo: null, requestId: null });
  await updateState({ ...ctx, readOnly: false }, state => { state.seen["AAAAAAAAAAAAAAAAAAAAAAAAAA"] = { discoveryId: "AAAAAAAAAAAAAAAAAAAAAAAAAA", name: "studio", version: "1.2", hints: "", network: "test", firstSeen: ctx.now, lastSeen: ctx.now, promptedAt: ctx.now }; });
  const rich = normalize(await liveSnapshot(ctx, { status }), ctx.home, ids);
  await publish({ ...ctx, readOnly: false }, [
    { type: "budget", data: { generatedAt: ctx.now, strategy: "old-release", planner: "codex", mode: "normal", providers: [], ranked: [] } },
    { type: "task", data: taskData(task) },
    { type: "config", data: { area: "strategy", at: ctx.now } },
    { type: "discovery.found", data: { discoveryId: "AAAAAAAAAAAAAAAAAAAAAAAAAA", name: "studio", version: "1.2" } },
    { type: "entity", data: { kind: "attention", id: "discovery:AAAAAAAAAAAAAAAAAAAAAAAAAA", value: { id: "discovery:AAAAAAAAAAAAAAAAAAAAAAAAAA", kind: "discovery" } } },
    { type: "entity", data: { kind: "counts", id: "counts", value: { attention: 2, running: 0 } } },
    { type: "alert", data: { key: "upgrade", level: "info", title: "Upgrade", body: "", at: ctx.now } },
    { type: "entity", data: { kind: "executor", id: "gone", removed: true } },
    { type: "config", data: { area: "discovery", at: ctx.now } },
    { type: "entity", data: { kind: "attention", id: "discovery:AAAAAAAAAAAAAAAAAAAAAAAAAA", removed: true } },
    { type: "entity", data: { kind: "counts", id: "counts", value: { attention: 1, running: 0 } } },
  ]);
  for (const since of [0, 1, 7, 9_007_199_254_740_992]) {
    const actual = await rustRequest(ctx, { op: "events", since });
    expect(JSON.stringify(normalize(actual, ctx.home, ids))).toBe(JSON.stringify(normalize(eventsSince(ctx, since), ctx.home, ids)));
  }
  const replayLast = eventsSince(ctx, 0).last;
  const eventCases = [
    eventsSince(ctx, 0),
    eventsSince(ctx, 1), // a pre-v3 cursor forces protocol reset
    eventsSince(ctx, 7), // retained outbox begins after the old-release seq
    eventsSince(ctx, 9_007_199_254_740_992), // current cursor with no newer event
  ].map(row => normalize(row, ctx.home, ids));
  const gapCtx = fakeCtx({ which: () => null });
  appendOutbox(gapCtx, [{ seq: 50, at: gapCtx.now, envelope: { type: "entity", data: { kind: "executor", id: "old", removed: true } } }]);
  expect(await rustRequest(gapCtx, { op: "events", since: 3_000_000_000_010 })).toEqual(eventsSince(gapCtx, 3_000_000_000_010));
  const gap = normalize(eventsSince(gapCtx, 3_000_000_000_010), gapCtx.home, ids);
  const stream = await handleV3(new Request("http://127.0.0.1/v3/events?since=0"), { getCtx: () => ctx, tailMs: 1000 });
  const reader = stream.body!.getReader();
  let initialFrames = "";
  while (!initialFrames.includes(`id: ${replayLast}\n`)) initialFrames += new TextDecoder().decode((await reader.read()).value);
  await publish({ ...ctx, readOnly: false }, [{ type: "entity", data: { kind: "executor", id: "new", value: { id: "new" } } }]);
  const wakeFrame = new TextDecoder().decode((await reader.read()).value);
  await reader.cancel();
  const sse = normalize({ contentType: stream.headers.get("content-type"), cacheControl: stream.headers.get("cache-control"), initialFrames, wakeFrame }, ctx.home, ids);
  const http = await handleV3(new Request("http://127.0.0.1/v3/events?since=-1"), { getCtx: () => ctx });
  const invalidCursor = { status: http.status, body: await http.json() };
  const populatedCtx = fakeCtx({ which: () => null, readOnly: true });
  const fixture = capacityFixture();
  writeJsonAtomic(join(populatedCtx.pacerHome, "fixture.json"), {});
  writeFileSync(join(populatedCtx.pacerHome, "strategy.yaml"), "planner: claude-code\naccounts:\n  claude-code: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  claude-code: {}\n  codex: {}\nhosts:\n  devbox:\n    ssh: build-host\n    max_tasks: 2\n", { mode: 0o600 });
  const populatedIds: string[] = [];
  for (const [index, state] of (["running", "done", "failed"] as const).entries()) {
    const itemCtx = { ...populatedCtx, now: populatedCtx.now - index };
    const item = createTask(itemCtx, { brief: { goal: `Fixture ${state}`, repo: populatedCtx.home }, kind: "feature", requestedExecutor: "codex", timeoutS: 60 });
    populatedIds.push(item.id);
    updateTask(itemCtx, item.id, row => {
      row.state = state;
      row.executor = "codex";
      if (state === "done") row.review = { accepted: true, kind: "feature", note: null, at: populatedCtx.now };
    });
  }
  writeJsonAtomic(join(populatedCtx.pacerHome, "state", "pause.json"), { until: populatedCtx.now + 90, reason: "fixture pause", by: "human" });
  writeJsonAtomic(join(populatedCtx.pacerHome, "state", "mode-hold.json"), { mode: "strict", until: populatedCtx.now + 30 });
  writeJsonAtomic(latestPath(populatedCtx), { v: 1, seq: 0, at: populatedCtx.now, budget: toBudget(fixture.st), mode: null, tasks: [], alerts: [], console: null });
  const populated = normalize(await liveSnapshot(populatedCtx, { status: async () => fixture.st }), populatedCtx.home, populatedIds);
  const warming = normalize(await liveSnapshot({ ...populatedCtx, now: populatedCtx.now + 1 }, { status: async () => { throw Error("status is warming up"); } }), populatedCtx.home, populatedIds);
  const failedStatus = normalize(await liveSnapshot({ ...populatedCtx, now: populatedCtx.now + 2 }, { status: async () => { throw Error("status unavailable"); } }), populatedCtx.home, populatedIds);
  const cachedStatus = normalize(await liveSnapshot({ ...populatedCtx, now: populatedCtx.now + 3 }), populatedCtx.home, populatedIds);
  const taskRows = [record("running", populatedCtx.now - 3 * 86400), record("done", populatedCtx.now - 86400), record("done", populatedCtx.now - 86400 - 1), record("failed", populatedCtx.now, { dismissed: true }), record("queued", populatedCtx.now)];
  const capRows = Array.from({ length: 205 }, (_, i) => record("queued", populatedCtx.now - i, { id: `cap-${String(i).padStart(3, "0")}` }));
  for (const records of [taskRows, capRows]) {
    const rust = await rustRequest(populatedCtx, { op: "tasks", records });
    expect(rust).toEqual(snapshotTasks(populatedCtx, records));
  }
  const windowRows = snapshotTasks(populatedCtx, taskRows);
  const capped = snapshotTasks(populatedCtx, capRows);
  const taskWindow = { states: windowRows.map(t => t.state), count: capped.length, first: capped[0]?.id, last: capped.at(-1)?.id };
  const console = { handle: "fixture", paneKey: "pane", pid: process.pid, startedAt: ctx.now - 20, heartbeatAt: ctx.now };
  writeJsonAtomic(consolePath(ctx), console);
  const retentionCtx = fakeCtx();
  appendOutbox(retentionCtx, Array.from({ length: 1001 }, (_, i) => ({ seq: i + 1, at: retentionCtx.now, envelope: { type: "config" as const, data: { area: "config", at: retentionCtx.now } } })));
  const retention = { size: statSync(outboxPath(retentionCtx)).size, events: eventsSince(retentionCtx, 1).events.length, reset: eventsSince(retentionCtx, 1).reset, first: eventsSince(retentionCtx, 1).events[0]?.seq };
  const oversizedCtx = fakeCtx();
  appendOutbox(oversizedCtx, [{ seq: 1, at: oversizedCtx.now, envelope: { type: "alert", data: { key: "large", level: "info", title: "x".repeat(OUTBOX_MAX_BYTES), body: "", at: oversizedCtx.now } } }]);
  const oversizedOutbox = { entries: readFileSync(outboxPath(oversizedCtx), "utf8").trimEnd().split("\n").length, overLimit: statSync(outboxPath(oversizedCtx)).size > OUTBOX_MAX_BYTES };
  const cursorBounds = [];
  for (const since of ["0", String(Number.MAX_SAFE_INTEGER), String(Number.MAX_SAFE_INTEGER + 1), "1.2", "NaN", "-1"]) {
    const response = await handleV3(new Request(`http://127.0.0.1/v3/events?since=${since}`), { getCtx: () => ctx });
    if (response.status === 200) {
      const cursorReader = response.body!.getReader();
      cursorBounds.push({ since, status: response.status, first: new TextDecoder().decode((await cursorReader.read()).value) });
      await cursorReader.cancel();
    } else cursorBounds.push({ since, status: response.status, body: await response.json() });
  }
  const observed = { empty, rich, eventCases, gap, sse, invalidCursor, populated, warming, failedStatus, cachedStatus, taskWindow, retention, oversizedOutbox, cursorBounds };
  if (process.env.UPDATE_READ_MODEL_GOLDEN === "1") {
    mkdirSync(join(import.meta.dir, "fixtures", "read-model"), { recursive: true });
    writeFileSync(golden, JSON.stringify(observed, null, 2) + "\n");
  }
  expect(observed).toEqual(JSON.parse(readFileSync(golden, "utf8")));
  } finally {
    if (previousTz === undefined) delete process.env.TZ;
    else process.env.TZ = previousTz;
  }
}, 120_000);

// --- Corrected session-probe parity matrix (coordinator-corrections supersede
// --- review on capacity: used/busy/full are ALL augmented by active sessions).
// Each scenario is an independent test() so a failure in one never prevents
// S4/S5 from running to completion.
const sessionStatus = () => ({ generatedAt: 1, strategy: "default", planner: "claude-code", mode: "normal", disabled: false,
  calendarPace: false, providers: [], executors: { ranked: [{ id: "codex", score: 1, verdict: "BEHIND", reason: "" }], excluded: [] } }) as never;

// A session fixture whose home owns deterministic tasks and SQLite rows.
// Pass `tasks` to (re)define per-scenario task row state so the owner's
// retention window and task snapshot are exercised; sessions are appended
// with explicit exit-file control (ended ones present exit evidence).
const sessionSetup = () => {
  const ctx = fakeCtx({ which: () => null });
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\naccounts:\n  claude-code: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  claude-code: {}\n  codex: {}\n");
  listAgentSessions(ctx); // install session registry and durable generation triggers
  const db = taskDatabase(ctx);
  const insert = (session: { id: string; task_id: string; executor: string; state: StoredAgentSession["state"]; exited?: boolean }) => {
    const dir = join(ctx.pacerHome, "agent-sessions", session.id, "1");
    mkdirSync(dir, { recursive: true });
    // Only sessions with exit evidence retire; 'starting' stays active. No
    // ambient process is launched (pid file left absent).
    if (session.exited) writeFileSync(join(dir, "exit"), "0");
    const record: StoredAgentSession = { id: session.id, task_id: session.task_id, ordinal: 1, executor: session.executor, request: "Probe", cwd: ctx.home, createdAt: ctx.now, rev: 1, attempt: 1, state: session.state, attempts: [{ number: 1, state: session.state }] };
    db.query("INSERT INTO agent_sessions(id,task,request_id,payload,record) VALUES(?,?,?,?,?)").run(session.id, session.task_id, session.id, "{}", JSON.stringify(record));
  };
  // A task the fixture can shape (state/dismissed) before any snapshot runs.
  const makeTask = (opts: { state?: string; dismissed?: boolean; requestedExecutor?: string | null }) => {
    const task = createTask(ctx, { brief: { goal: "Probe sessions", repo: ctx.home }, kind: null, requestedExecutor: opts.requestedExecutor ?? null, timeoutS: 60 });
    updateTask(ctx, task.id, row => { if (opts.state) (row as { state: string }).state = opts.state; if (opts.dismissed) (row as { dismissed: boolean }).dismissed = true; });
    return task;
  };
  const assert = async (includeSessions: boolean, _protocol: 3, asm: (expected: any, actual: any) => void) => {
    const expected = await tsSnapshot(ctx, { status: sessionStatus });
    const actual = await rustSnapshot(ctx, expected, { status: sessionStatus, includeSessions });
    if (asm) asm(expected, actual);
    expect(JSON.stringify(normalize(actual, ctx.home, []))).toBe(JSON.stringify(normalize(expected, ctx.home, [])));
  };
  const both = [3] as const;
  return { ctx, insert, makeTask, assert, both };
};

test("S1 legacy-absent sessions node reproduces the owner byte-for-byte", async () => {
  const previousTz = process.env.TZ;
  process.env.TZ = "Asia/Ho_Chi_Minh";
  try {
    const { assert, both } = sessionSetup();
    for (const protocol of both) await assert(false, protocol, (e, a) => { expect(a.snapshot.machine.used).toBe(e.snapshot.machine.used); });
  } finally { if (previousTz === undefined) delete process.env.TZ; else process.env.TZ = previousTz; }
}, 120_000);

test("S2 explicit empty session table reproduces the owner byte-for-byte", async () => {
  const previousTz = process.env.TZ;
  process.env.TZ = "Asia/Ho_Chi_Minh";
  try {
    const { assert, both } = sessionSetup();
    for (const protocol of both) await assert(true, protocol, (e, a) => { expect(a.snapshot.machine.used).toBe(e.snapshot.machine.used); });
  } finally { if (previousTz === undefined) delete process.env.TZ; else process.env.TZ = previousTz; }
}, 120_000);

test("S3 one starting session on a running task: used, per-task session, capacity and today all fold", async () => {
  const previousTz = process.env.TZ;
  process.env.TZ = "Asia/Ho_Chi_Minh";
  try {
    const { insert, makeTask, assert, both } = sessionSetup();
    const task = makeTask({ state: "running", requestedExecutor: "codex" });
    insert({ id: "ses-s3", task_id: task.id, executor: "codex", state: "starting" });
    for (const protocol of both) await assert(true, protocol, (e, a) => {
      expect(a.snapshot.machine.used).toBe(e.snapshot.machine.used);
      // capacity executors: one codex slot used by the active session
      expect(a.snapshot.capacity?.executors?.["codex"]?.used).toBe(e.snapshot.capacity?.executors?.["codex"]?.used);
    });
  } finally { if (previousTz === undefined) delete process.env.TZ; else process.env.TZ = previousTz; }
}, 120_000);

test("S4 two sessions on T1 + two on T2 (two share task+executor): per-task and per-executor fold, full from augmented", async () => {
  const previousTz = process.env.TZ;
  process.env.TZ = "Asia/Ho_Chi_Minh";
  try {
    const { insert, makeTask, assert, both } = sessionSetup();
    const t1 = makeTask({ state: "running", requestedExecutor: "codex" });
    const t2 = makeTask({ state: "queued", requestedExecutor: "codex" });
    insert({ id: "ses-s4-a", task_id: t1.id, executor: "codex", state: "starting" });
    insert({ id: "ses-s4-b", task_id: t1.id, executor: "codex", state: "starting" });
    insert({ id: "ses-s4-c", task_id: t2.id, executor: "codex", state: "starting" });
    insert({ id: "ses-s4-d", task_id: t2.id, executor: "codex", state: "starting" });
    for (const protocol of both) await assert(true, protocol, (e, a) => {
      expect(a.snapshot.machine.used).toBe(e.snapshot.machine.used);
      // Every active session must be counted; per-task overlay aligns by id.
      const tasks = Object.entries(a.snapshot.tasks ?? {});
      const withSessions = tasks.filter(([, t]) => (t as any).activeAgentSessions);
      expect(withSessions.length).toBe(Object.entries(e.snapshot.tasks ?? {}).filter(([, t]) => (t as any).activeAgentSessions).length);
    });
  } finally { if (previousTz === undefined) delete process.env.TZ; else process.env.TZ = previousTz; }
}, 120_000);

test("S5 ended + retained old dismissed task with an active session: used from active only", async () => {
  const previousTz = process.env.TZ;
  process.env.TZ = "Asia/Ho_Chi_Minh";
  try {
    const { insert, makeTask, assert, both } = sessionSetup();
    const old = makeTask({ state: "done", dismissed: true }); // terminal, outside retention window
    const running = makeTask({ state: "running", requestedExecutor: "codex" });
    insert({ id: "ses-s5-old", task_id: old.id, executor: "codex", state: "starting" }); // retained via session
    insert({ id: "ses-s5-done", task_id: running.id, executor: "codex", state: "ended", exited: true }); // excluded from active
    for (const protocol of both) await assert(true, protocol, (e, a) => {
      expect(a.snapshot.machine.used).toBe(e.snapshot.machine.used);
      expect(e.snapshot.machine.used).toBe(2); // 1 running local task + retained active session
    });
  } finally { if (previousTz === undefined) delete process.env.TZ; else process.env.TZ = previousTz; }
}, 120_000);

test("S6 running locals + ended locally + active on remote: used = running_local + active, folding only local", async () => {
  const previousTz = process.env.TZ;
  process.env.TZ = "Asia/Ho_Chi_Minh";
  try {
    const { insert, makeTask, assert, both } = sessionSetup();
    const local = makeTask({ state: "running", requestedExecutor: "codex" });
    const remote = makeTask({ state: "running", requestedExecutor: "codex" });
    insert({ id: "ses-s6-local-ended", task_id: local.id, executor: "codex", state: "ended", exited: true }); // ended locally
    insert({ id: "ses-s6-remote", task_id: remote.id, executor: "codex", state: "starting" }); // active on remote
    for (const protocol of both) await assert(true, protocol, (e, a) => {
      expect(a.snapshot.machine.used).toBe(e.snapshot.machine.used);
      // Two running locals + one active remote session.
      expect(e.snapshot.machine.used).toBe(3);
    });
  } finally { if (previousTz === undefined) delete process.env.TZ; else process.env.TZ = previousTz; }
}, 120_000);

test("S7 zero-omission: active sessions on tasks absent from the window still count everywhere", async () => {
  const previousTz = process.env.TZ;
  process.env.TZ = "Asia/Ho_Chi_Minh";
  try {
    const { insert, makeTask, assert, both } = sessionSetup();
    const outside = makeTask({ state: "done" }); // old terminal, excluded from window but has a live session
    const running = makeTask({ state: "running", requestedExecutor: "codex" });
    insert({ id: "ses-s7-outside", task_id: outside.id, executor: "codex", state: "starting" });
    insert({ id: "ses-s7-running", task_id: running.id, executor: "codex", state: "starting" });
    for (const protocol of both) await assert(true, protocol, (e, a) => {
      expect(a.snapshot.machine.used).toBe(e.snapshot.machine.used);
      expect(e.snapshot.machine.used).toBe(3); // 1 running local + 2 active sessions, none omitted
    });
  } finally { if (previousTz === undefined) delete process.env.TZ; else process.env.TZ = previousTz; }
}, 120_000);

test("S8 capacity op drives real TS buildExecutors vs Rust probe (status/strategy order enforced)", async () => {
  const previousTz = process.env.TZ;
  process.env.TZ = "Asia/Ho_Chi_Minh";
  try {
    const { ctx, insert, makeTask } = sessionSetup();
    // status.planner is the string "claude-code" while strategy.planner is the
    // object {agent,account}. Under the old swapped call the probe passed
    // strategy as the status and status as the strategy: `executors` then read
    // planner from the wrong object, changed the runner filter and emitted a
    // different executors list. Both sides here see identical inputs, so the
    // only way the lists diverge is the argument ordering at the call site.
    const task = makeTask({ state: "running", requestedExecutor: "codex" });
    insert({ id: "ses-cap-1", task_id: task.id, executor: "codex", state: "starting" });
    const st = sessionStatus();
    const strategy = loadStrategy(ctx);
    const tasks = snapshotTasks(ctx, [record("running", ctx.now - 10, { executor: "codex" })]);
    const expected = buildExecutors(st, strategy, tasks, ctx.now, ctx);
    const active = [{ task_id: task.id, executor: "codex" }];
    // No expected argument: rustRequest only captures a snapshot corpus entry
    // when one is supplied, so this stays a live comparison and the 25-case
    // snapshot corpus on future export remains untouched.
    const actual = (await rustRequest(ctx, {
      op: "capacity",
      status: JSON.parse(JSON.stringify(st)),
      strategy: JSON.parse(JSON.stringify(strategy)),
      sessions: { revision: "cap-probe", active },
      tasks,
    })) as { executors: unknown };
    expect(JSON.stringify(actual.executors)).toBe(JSON.stringify(expected));
  } finally { if (previousTz === undefined) delete process.env.TZ; else process.env.TZ = previousTz; }
}, 120_000);

test("native replay keeps discovery aggregates through warm appends and rotation", async () => {
  const ctx = fakeCtx();
  mkdirSync(join(ctx.pacerHome, "link"), { recursive: true });
  const row = (seq: number, kind: string, id: string, removed = false) => JSON.stringify({ seq, envelope: { type: "entity", data: { kind, id, removed, value: { attention: 2 } } } }) + "\n";
  const check = async (since: number) => {
    expect(await rustRequest(ctx, { op: "events", since })).toEqual(JSON.parse(JSON.stringify(eventsSince(ctx, since))));
  };
  writeFileSync(outboxPath(ctx), row(1, "attention", "discovery:open") + row(2, "counts", "counts"));
  await check(0);
  await check(V3_CURSOR_BASE + 2);
  appendFileSync(outboxPath(ctx), row(3, "counts", "counts") + row(4, "attention", "discovery:open", true) + row(5, "counts", "counts"));
  await check(2);
  await check(V3_CURSOR_BASE + 2);
  const { renameSync } = await import("node:fs");
  writeFileSync(outboxPath(ctx) + ".replacement", row(10, "counts", "counts"));
  renameSync(outboxPath(ctx) + ".replacement", outboxPath(ctx));
  await check(2);
  await check(V3_CURSOR_BASE + 2);
});
