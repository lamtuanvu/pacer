/** Capture TypeScript reference replies for native session read ops (before handler removal). */
import { writeFileSync, mkdirSync, chmodSync } from "node:fs";
import { join } from "node:path";
import { callOp } from "../../src/api/ops";
import { CoreError } from "../../src/core/errors";
import { fakeCtx, tmpDir } from "../../test/helpers";
import { writeJsonAtomic } from "../../src/fsutil";
import { reconcileTaskJson } from "../../src/tasks/store";
import { createDraft } from "../../src/attachments/store";
import type { Ctx } from "../../src/types";

const TASK = "t-20261027-120000-abcd";

type PortableSeed = {
  files?: [string, string][];
  task?: Record<string, unknown>;
  chmod?: [string, number][];
  agentRecord?: Record<string, unknown>;
  agentId?: string;
};

type Row = {
  name: string;
  op: string;
  seed?: PortableSeed;
  params?: unknown;
  ok: boolean;
  result?: unknown;
  error?: { code: string; message: string };
};

function stripVolatile(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(stripVolatile);
  if (!value || typeof value !== "object") return value;
  const out: Record<string, unknown> = {};
  for (const [key, entry] of Object.entries(value as Record<string, unknown>)) {
    if (key === "createdAt" || key === "modified" || key === "ownerTask") continue;
    if (key === "cwd" && typeof entry === "string" && entry.endsWith("/repo")) {
      out[key] = "repo";
      continue;
    }
    out[key] = stripVolatile(entry);
  }
  return out;
}

async function captureOp(name: string, op: string, ctx: Ctx, params: unknown, seed: PortableSeed): Promise<Row> {
  try {
    const result = stripVolatile(await callOp(ctx, op, params));
    return { name, op, seed, params, ok: true, result };
  } catch (error) {
    const e = error as CoreError;
    return {
      name, op, seed, params, ok: false,
      error: { code: e.code ?? "internal", message: e.message ?? String(error) },
    };
  }
}

function fileSetup() {
  return {
    files: [[`repo/src/main.ts`, "const answer = 42;\n"], [`repo/README.md`, "# Hello\n"], [`.pacer/runs/${TASK}/2/session.ckpt`, "{}"]],
    task: {
      id: TASK, rev: 1, state: "running", createdAt: 1,
      brief: { goal: "view", repo: "repo" }, attempts: [],
      run: { attempt: 2, workdir: "repo", runDir: "2", host: null, mode: "current" },
    },
  } satisfies PortableSeed;
}

function materialize(seed: PortableSeed) {
  const home = tmpDir();
  const ctx = fakeCtx({ home, pacerHome: join(home, ".pacer") });
  mkdirSync(ctx.pacerHome, { recursive: true });
  for (const [path, mode] of seed.chmod ?? []) chmodSync(join(home, path), mode);
  for (const [rel, body] of seed.files ?? []) {
    const target = join(home, rel);
    mkdirSync(join(target, ".."), { recursive: true });
    writeFileSync(target, body);
  }
  if (seed.task) {
    const workdir = join(home, String(seed.task.run?.workdir ?? "repo"));
    const runDir = join(ctx.pacerHome, "runs", TASK, String(seed.task.run?.runDir ?? "2"));
    const task = {
      ...seed.task,
      brief: { ...(seed.task.brief as object), repo: workdir },
      run: { ...(seed.task.run as object), workdir, dir: runDir },
    };
    writeJsonAtomic(join(ctx.pacerHome, "tasks", `${TASK}.json`), task);
    reconcileTaskJson(ctx);
  }
  if (seed.agentRecord && seed.agentId) {
    const db = new (require("bun:sqlite") as typeof import("bun:sqlite")).Database(join(ctx.pacerHome, "state/tasks.db"));
    db.run("CREATE TABLE IF NOT EXISTS agent_sessions (id TEXT PRIMARY KEY, task TEXT NOT NULL, request_id TEXT NOT NULL UNIQUE, payload TEXT NOT NULL, record TEXT NOT NULL)");
    db.run("CREATE TABLE IF NOT EXISTS agent_session_revision(id INTEGER PRIMARY KEY CHECK(id=1), generation INTEGER NOT NULL)");
    db.run("INSERT OR IGNORE INTO agent_session_revision VALUES(1,0)");
    const cwd = join(home, "repo");
    db.run("INSERT INTO agent_sessions(id, task, request_id, payload, record) VALUES(?,?,?,?,?)",
      [seed.agentId, TASK, "first", "{}", JSON.stringify({ ...seed.agentRecord, cwd })]);
    db.close();
  }
  return { ctx, seed };
}

export async function recordSessionReads() {
  const rows: Row[] = [];

  for (const [name, op, params, seed] of [
    ["file-read-main-line-col", "session.file.read", { id: TASK, attempt: 2, reference: "src/main.ts:1:7" }, fileSetup()],
    ["file-read-stale-attempt", "session.file.read", { id: TASK, attempt: 1, reference: "src/main.ts" }, fileSetup()],
    ["file-read-traversal", "session.file.read", { id: TASK, attempt: 2, reference: "../secret.txt" }, fileSetup()],
    ["file-read-markdown", "session.file.read", { id: TASK, attempt: 2, reference: "README.md" }, fileSetup()],
    ["file-read-missing", "session.file.read", { id: TASK, attempt: 2, reference: "src/gone.ts" }, fileSetup()],
    ["task-session-running", "task.session", { id: TASK }, fileSetup()],
    ["agent-list-empty", "session.agent.list", {}, fileSetup()],
    ["agent-list-unknown-task", "session.agent.list", { task_id: "t-20231114-010203-ffff" }, fileSetup()],
    ["agent-get-missing", "session.agent.get", { task_id: TASK, id: "6f1c2a4e-9b7d-4c3e-8a21-0d5e7f9b1c2a" }, fileSetup()],
  ] as const) {
    const { ctx } = materialize(seed);
    rows.push(await captureOp(name, op, ctx, params, seed));
  }

  const noRun = { ...fileSetup(), task: { id: TASK, rev: 1, state: "done", createdAt: 1, brief: { goal: "view", repo: "repo" }, attempts: [] } };
  rows.push(await captureOp("task-session-none", "task.session", materialize(noRun).ctx, { id: TASK }, noRun));

  const offline = {
    ...fileSetup(),
    files: [...(fileSetup().files ?? []), [`.pacer/runs/${TASK}/1/session.ckpt`, '{"cols":80,"rows":24}'], [`.pacer/runs/${TASK}/1/exit`, "0"]] as [string, string][],
    task: { id: TASK, rev: 1, state: "done", createdAt: 1, brief: { goal: "view", repo: "repo" }, attempts: [], run: { attempt: 1, workdir: "repo", runDir: "1", host: null } },
  };
  rows.push(await captureOp("task-session-offline-builtin", "task.session", materialize(offline).ctx, { id: TASK }, offline));

  const agentId = "6f1c2a4e-9b7d-4c3e-8a21-0d5e7f9b1c2b";
  const withAgent = {
    ...fileSetup(),
    task: { id: TASK, rev: 2, state: "running", createdAt: 1, brief: { goal: "view", repo: "repo" }, attempts: [], backend: "direct", worktree: "repo", run: { attempt: 2, workdir: "repo", runDir: "2", host: null } },
    agentId,
    agentRecord: { id: agentId, task_id: TASK, ordinal: 1, executor: "codex", request: "Review", cwd: "repo", createdAt: 1, rev: 1, attempt: 1, state: "ended", attempts: [{ number: 1, state: "ended" }] },
  };
  const agentCtx = materialize(withAgent).ctx;
  rows.push(await captureOp("agent-list-one", "session.agent.list", agentCtx, { task_id: TASK }, withAgent));
  rows.push(await captureOp("agent-get-one", "session.agent.get", agentCtx, { task_id: TASK, id: agentId }, withAgent));

  try {
    const home = tmpDir();
    const ctx = fakeCtx({ home, pacerHome: join(home, ".pacer") });
    mkdirSync(join(ctx.pacerHome, "state"), { recursive: true });
    chmodSync(join(ctx.pacerHome, "state"), 0o500);
    const draft = createDraft(ctx);
    rows.push({ name: "draft-create", op: "session.draft.create", params: {}, ok: true, result: { id: draft.id } });
  } catch (error) {
    const e = error as CoreError;
    rows.push({
      name: "draft-create-unwritable",
      op: "session.draft.create",
      params: {},
      ok: false,
      error: { code: e.code ?? "internal", message: e.message ?? String(error) },
    });
  }

  return rows;
}

if (import.meta.main) {
  writeFileSync(
    new URL("../../test/fixtures/sessions/session-reads-parity.json", import.meta.url),
    JSON.stringify(await recordSessionReads(), null, 2) + "\n",
  );
}