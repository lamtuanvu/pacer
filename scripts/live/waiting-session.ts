/** Disposable interactive hosts for live messaging checks; no executor is started. */
import { appendFileSync, mkdirSync, renameSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { join } from "node:path";
import { createHash, randomBytes } from "node:crypto";
import { assertNotRealInstall } from "../lib/real-install-guard";
import { createTask, openSeedDb, readTask, updateTask, type SeedCtx } from "../lib/task-seed";
import { ViewerHub } from "../lib/viewer-hub";

// Session wire frame (`wire` of the service's session framing): type byte, u32 big-endian length, body.
const FrameType = { snapshot: 2 } as const;
function wire(type: number, body: unknown): Buffer {
  const data = body instanceof Uint8Array ? Buffer.from(body) : Buffer.from(JSON.stringify(body));
  const header = Buffer.alloc(5); header[0] = type; header.writeUInt32BE(data.length, 1);
  return Buffer.concat([header, data]);
}

/** The sandbox the launcher gave this process; there is deliberately no fallback to the default home. */
function sandboxCtx(): SeedCtx {
  const pacerHome = process.env.PACER_HOME, home = process.env.HOME;
  if (!pacerHome || !home) throw Error("waiting-session requires HOME and PACER_HOME to name the sandbox");
  assertNotRealInstall(pacerHome, "waiting-session fixtures");
  return { home, pacerHome, now: Date.now() / 1000 };
}

interface QuestionMessage { id: string; kind: string }
const MESSAGES_SCHEMA = `CREATE TABLE IF NOT EXISTS messages(
  id TEXT PRIMARY KEY, task_id TEXT NULL, root_id TEXT NOT NULL, sender TEXT NOT NULL, recipient TEXT NOT NULL,
  kind TEXT NOT NULL, body TEXT NOT NULL, reply_to TEXT NULL, request_id TEXT NULL, status TEXT NOT NULL,
  created_at REAL NOT NULL, delivered_at REAL NULL, read_at REAL NULL, turn_id TEXT NULL, fingerprint TEXT NULL);
CREATE UNIQUE INDEX IF NOT EXISTS messages_request ON messages(sender, request_id) WHERE request_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS messages_recipient ON messages(recipient, status);
CREATE INDEX IF NOT EXISTS messages_task ON messages(task_id);
CREATE INDEX IF NOT EXISTS messages_turn ON messages(turn_id);
CREATE TABLE IF NOT EXISTS msg_turns(id TEXT PRIMARY KEY, task_id TEXT NOT NULL, root_id TEXT NOT NULL, started_at REAL NOT NULL, ended_at REAL NULL, outcome TEXT NULL);
CREATE INDEX IF NOT EXISTS msg_turns_root ON msg_turns(root_id);`;

/**
 * `pacer ask` for a running root task whose parent is the unidentified local caller: record the question on the
 * task and file it as a pending question message to `external:local`, as the service's `ask` does for such a task.
 */
function ask(ctx: SeedCtx, id: string, text: string): void {
  const task = readTask(ctx, id);
  if (!task) throw Error(`unknown task ${id}`);
  if (task.question && task.question.answer === undefined) throw Error("already asked; stop and wait for the answer");
  if (task.state !== "running") throw Error("task is not running");
  updateTask(ctx, id, t => { t.question = { text, at: ctx.now }; });
  const recipient = task.origin ?? "human", sender = `task:${id}`;
  const fingerprint = createHash("sha256").update(JSON.stringify([recipient, "question", createHash("sha256").update(text).digest("hex")])).digest("hex");
  const db = openSeedDb(ctx);
  try {
    db.exec(MESSAGES_SCHEMA);
    db.query("INSERT OR IGNORE INTO messages(id,task_id,root_id,sender,recipient,kind,body,reply_to,request_id,status,created_at,fingerprint) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)")
      .run(`m-${Math.round(ctx.now * 1000).toString().padStart(14, "0")}-${randomBytes(4).toString("hex")}`, id, sender, sender, recipient, "question", text, null, `ask:${id}:${ctx.now}`, "pending", ctx.now, fingerprint);
  } finally { db.close(); }
}

function questionOf(ctx: SeedCtx, taskId: string): QuestionMessage {
  const db = openSeedDb(ctx);
  try {
    return db.query<QuestionMessage, [string]>("SELECT id, kind FROM messages WHERE task_id=? AND kind='question' ORDER BY id LIMIT 1").get(taskId)!;
  } finally { db.close(); }
}

async function main() {
  const ctx = sandboxCtx();
  const fixtures = [];
  for (const name of ["cli", "http", "retry", "stale", "message"]) {
    const dir = join(ctx.pacerHome, `waiting-${name}`);
    mkdirSync(dir, { mode: 0o700 });
    const script = join(dir, "run.sh");
    writeFileSync(script, "#!/bin/sh\nwhile :; do sleep 1; done\n", { mode: 0o700 });
    const proc = Bun.spawn(["/bin/sh", script, dir], { stdin: "ignore", stdout: "ignore", stderr: "ignore" });
    writeFileSync(join(dir, "pid"), String(proc.pid));
    writeFileSync(join(dir, "interactive.json"), "{}");
    // Relative to the sandbox repo, keeping Unix socket names below macOS's limit.
    const socket = `../home/waiting-${name}.sock`;
    writeFileSync(join(dir, "session.sock.path"), socket);
    writeFileSync(join(dir, "session-status.json"), JSON.stringify({ status: "needs-input", summary: "waiting", at: 1000 }));
    const hub = new ViewerHub(() => wire(FrameType.snapshot, {}), () => null, fn => fn(), () => {},
      (viewers, controller) => writeFileSync(join(dir, "session.state"), JSON.stringify({ viewers, controller, cols: 120, rows: 40 })),
      { input: bytes => appendFileSync(join(dir, "input"), bytes, { mode: 0o600 }), resize() {}, release() {} });
    const server = createServer(socket => hub.add(socket));
    await new Promise<void>((resolve, reject) => { server.once("error", reject); server.listen(socket, resolve); });
    const task = createTask(ctx, { brief: { goal: `Live waiting fixture: ${name}`, repo: ctx.home }, kind: "debug", requestedExecutor: "codex", timeoutS: 600 });
    updateTask(ctx, task.id, t => {
      t.state = "running"; t.origin = "external:local";
      t.run = { dir, attempt: 1, executor: "codex", startedAt: ctx.now, mode: "new", workdir: ctx.home, logFile: "/dev/null" };
      t.attempts = [];
    });
    ask(ctx, task.id, "Which branch?");
    const question = questionOf(ctx, task.id);
    if (name === "stale") {
      updateTask(ctx, task.id, t => { t.question!.answer = "old"; t.question!.answeredAt = ctx.now; });
      ask({ ...ctx, now: ctx.now + 1 }, task.id, "Which retry?");
    }
    fixtures.push({ name, task: task.id, question: question.id, dir });
  }
  // The launcher polls for this file and reads it as soon as it exists, so publish it atomically.
  const manifest = join(ctx.pacerHome, "waiting-fixtures.json");
  writeFileSync(`${manifest}.tmp`, JSON.stringify(fixtures, null, 2) + "\n", { mode: 0o600 });
  renameSync(`${manifest}.tmp`, manifest);
}
if (import.meta.main) main().catch(error => { console.error(error); process.exitCode = 1; });
