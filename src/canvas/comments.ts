// Comment threads on canvas boards (phase 2). Stored in the task store beside the phase 1
// tables. Times here are unix SECONDS (ctx.now), like messaging and attention. Comment writes
// never bump the project revision (the project rev tracks the canvas index only).
import { randomBytes } from "node:crypto";
import { CoreError } from "../core/errors";
import { byRequest, messagesDatabase } from "../messaging/store";
import type { Message } from "../messaging/types";
import type { Ctx } from "../types";
import { anchorSchema, type Anchor } from "./anchor";
import { canvasDatabase, getProject } from "./store";

export type { Anchor } from "./anchor";
export type ThreadState = "open" | "addressed" | "resolved";
export type DeliveryState = "draft" | "queued" | "delivered" | "read" | "addressed";
/** `author` is a participant id. On the person's comments, `unsent` is one only they may see, `undelivered` one sent that has not reached an agent. */
export interface Comment { id: string; threadId: string; author: string; text: string; at: number; revision?: string; unsent?: true; undelivered?: true }
export interface Thread {
  id: string; projectId: string; anchor: Anchor; state: ThreadState; delivery: DeliveryState;
  addressedBy?: string; addressedRevision?: string;
  /** The participant the thread was last delivered to (`task:<id>` or an external session). */
  sentTo?: string;
  comments: Comment[]; rev: number; createdAt: number; updatedAt: number;
}

export const COMMENT_TEXT_LIMIT = 4000;
/** Each change publishes the whole thread as one event, so a thread's size is bounded. */
export const THREAD_COMMENT_LIMIT = 100;
export const THREAD_TEXT_LIMIT = 64_000;
export const PROJECT_THREAD_LIMIT = 2000;
const BASE32 = "abcdefghijklmnopqrstuvwxyz234567";
const THREAD_STATES: readonly ThreadState[] = ["open", "addressed", "resolved"];
const DELIVERY_STATES: readonly DeliveryState[] = ["draft", "queued", "delivered", "read", "addressed"];
const HUMAN = "human";

function newId(prefix: string): string {
  let id = `${prefix}_`;
  for (const byte of randomBytes(10)) id += BASE32[byte % 32];
  return id;
}
export const newThreadId = (): string => newId("cth");
export const newCommentId = (): string => newId("ccm");
export const newBatchId = (): string => newId("cbt");

type RawThread = {
  id: string; project_id: string; anchor: string; state: ThreadState; delivery: DeliveryState;
  addressed_by: string | null; addressed_revision: string | null; sent_to: string | null; rev: number; created_at: number; updated_at: number;
};
type RawComment = { id: string; thread_id: string; author: string; text: string; at: number; revision: string | null; sent: number; delivered: number };

const toComment = (r: RawComment): Comment => ({
  id: r.id, threadId: r.thread_id, author: r.author, text: r.text, at: r.at, ...(r.revision !== null ? { revision: r.revision } : {}),
  ...(r.author !== HUMAN || r.delivered ? {} : r.sent ? { undelivered: true } : { unsent: true }),
});
const toThread = (r: RawThread, comments: Comment[]): Thread => ({
  id: r.id, projectId: r.project_id, anchor: JSON.parse(r.anchor) as Anchor, state: r.state, delivery: r.delivery,
  ...(r.addressed_by !== null ? { addressedBy: r.addressed_by } : {}),
  ...(r.addressed_revision !== null ? { addressedRevision: r.addressed_revision } : {}),
  ...(r.sent_to !== null ? { sentTo: r.sent_to } : {}),
  comments, rev: r.rev, createdAt: r.created_at, updatedAt: r.updated_at,
});

function checkText(text: string): void {
  if (typeof text !== "string" || text.trim() === "") throw new CoreError("invalid_input", "a comment needs text");
  if (text.length > COMMENT_TEXT_LIMIT) throw new CoreError("invalid_input", `a comment is limited to ${COMMENT_TEXT_LIMIT} characters`);
}
function checkAuthor(author: string): void {
  if (typeof author !== "string" || author === "") throw new CoreError("invalid_input", "a comment needs an author");
}
function checkAnchor(a: Anchor): Anchor {
  const parsed = anchorSchema.safeParse(a);
  if (!parsed.success) throw new CoreError("invalid_input", `anchor ${parsed.error.issues.map(i => `${i.path.join(".") || "value"}: ${i.message}`).join("; ")}`);
  return parsed.data;
}

function load(db: ReturnType<typeof canvasDatabase>, id: string): Thread {
  const row = db.query<RawThread, [string]>("SELECT * FROM canvas_threads WHERE id = ?").get(id);
  if (!row) throw new CoreError("not_found", `unknown comment thread ${id}`);
  return toThread(row, commentsOf(db, id));
}
function commentsOf(db: ReturnType<typeof canvasDatabase>, threadId: string): Comment[] {
  return db.query<RawComment, [string]>("SELECT id, thread_id, author, text, at, revision, sent, delivered FROM canvas_comments WHERE thread_id = ? ORDER BY seq").all(threadId).map(toComment);
}
function insertComment(db: ReturnType<typeof canvasDatabase>, threadId: string, author: string, text: string, at: number, requestId?: string): void {
  const seq = db.query<{ n: number }, [string]>("SELECT COALESCE(MAX(seq), 0) + 1 AS n FROM canvas_comments WHERE thread_id = ?").get(threadId)!.n;
  db.query("INSERT INTO canvas_comments(id, thread_id, author, text, at, revision, seq, request_id) VALUES(?,?,?,?,?,NULL,?,?)").run(newCommentId(), threadId, author, text, at, seq, requestId ?? null);
}
function checkRev(t: Thread, expectRev: number | undefined): void {
  if (expectRev !== undefined && t.rev !== expectRev) throw new CoreError("conflict", `comment thread ${t.id} is at revision ${t.rev}, not ${expectRev}`);
}

export function getThread(ctx: Ctx, id: string): Thread | null {
  try { return load(canvasDatabase(ctx), id); } catch (e) {
    if (e instanceof CoreError && e.code === "not_found") return null;
    throw e;
  }
}

/** The thread as agents see it: without the person's unsent comments, and null while none was sent. */
export function agentThread(t: Thread): Thread | null {
  const comments = t.comments.filter(c => !c.unsent);
  if (comments.length === t.comments.length) return t;
  return comments.some(c => c.author === HUMAN) ? { ...t, comments } : null;
}

/** The message that carries a batch, if one was sent. */
const batchMessageOf = (ctx: Ctx, batchId: string): Message | null => byRequest(ctx, HUMAN, `canvas:${batchId}`);
/**
 * The message was read, or claimed by a turn of its recipient. A live turn claims it to type it into the agent's
 * terminal, and is recorded only once that is done: until then, or if typing failed, the agent does not have it.
 */
export function taken(ctx: Ctx, m: Pick<Message, "status" | "turnId"> | null): boolean {
  if (m?.status !== "delivered") return m?.status === "read";
  return !m.turnId?.includes("#live.")
    || !!messagesDatabase(ctx).query("SELECT 1 FROM msg_turns WHERE id = ? AND outcome IS NOT 'input-failed'").get(m.turnId);
}

/**
 * Marks delivered the thread's sent comments whose message was taken; `by` narrows it to that agent's
 * messages. Returns whether any sent comment is left undelivered.
 */
export function markReceived(ctx: Ctx, threadId: string, by: string | null): boolean {
  const db = canvasDatabase(ctx);
  const due = db.query<{ id: string; batch_id: string | null }, [string, string]>(
    "SELECT id, batch_id FROM canvas_comments WHERE thread_id = ? AND author = ? AND sent = 1 AND delivered = 0").all(threadId, HUMAN);
  const left = due.filter(c => {
    const m = c.batch_id === null ? null : batchMessageOf(ctx, c.batch_id);
    return !(m && taken(ctx, m) && (by === null || m.to === by));
  });
  for (const c of due) if (!left.includes(c)) db.query("UPDATE canvas_comments SET delivered = 1 WHERE id = ?").run(c.id);
  return left.length > 0;
}

const requestMismatch = (): CoreError => new CoreError("conflict", "That request id was already used for a different comment");

/**
 * A new open draft thread with its first comment. Does not move the project revision. A call repeated with the
 * same `requestId` (its answer was lost, say) returns the thread it made.
 */
export function addThread(ctx: Ctx, projectId: string, anchor: Anchor, text: string, author: string, requestId?: string): Thread {
  anchor = checkAnchor(anchor);
  checkText(text);
  checkAuthor(author);
  if (!getProject(ctx, projectId)) throw new CoreError("not_found", `unknown canvas project ${projectId}`);
  const db = canvasDatabase(ctx);
  return db.transaction((): Thread => {
    const prior = requestId === undefined ? null : db.query<{ id: string; anchor: string; text: string }, [string, string, string]>(
      `SELECT t.id, t.anchor, c.text FROM canvas_comments c JOIN canvas_threads t ON t.id = c.thread_id
       WHERE c.request_id = ? AND c.author = ? AND c.seq = 1 AND t.project_id = ?`).get(requestId, author, projectId);
    if (prior) {
      if (prior.text !== text || prior.anchor !== JSON.stringify(anchor)) throw requestMismatch();
      return load(db, prior.id);
    }
    const count = db.query<{ n: number }, [string]>("SELECT COUNT(*) AS n FROM canvas_threads WHERE project_id = ?").get(projectId)!.n;
    if (count >= PROJECT_THREAD_LIMIT) throw new CoreError("too_large", `a canvas project is limited to ${PROJECT_THREAD_LIMIT} comment threads`);
    const id = newThreadId();
    db.query(`INSERT INTO canvas_threads(id, project_id, view, file, board, anchor, state, delivery, addressed_by, addressed_revision, rev, created_at, updated_at)
      VALUES(?,?,?,?,?,?,'open','draft',NULL,NULL,0,?,?)`)
      .run(id, projectId, anchor.view, anchor.file, anchor.board, JSON.stringify(anchor), ctx.now, ctx.now);
    insertComment(db, id, author, text, ctx.now, requestId);
    return load(db, id);
  }).immediate();
}

/**
 * Appends a comment and bumps the thread revision. A human reply on a thread already past
 * `draft` puts it back to `draft` (it has new content to send); an agent reply leaves delivery alone.
 * Repeated with the same `requestId`, it changes nothing.
 */
export function replyThread(ctx: Ctx, threadId: string, text: string, author: string, expectRev?: number, requestId?: string): Thread {
  checkText(text);
  checkAuthor(author);
  const db = canvasDatabase(ctx);
  return db.transaction((): Thread => {
    const cur = load(db, threadId);
    const prior = requestId === undefined ? null : db.query<{ text: string }, [string, string, string]>("SELECT text FROM canvas_comments WHERE request_id = ? AND author = ? AND thread_id = ?").get(requestId, author, threadId);
    if (prior) {
      if (prior.text !== text) throw requestMismatch();
      return cur;
    }
    checkRev(cur, expectRev);
    const size = cur.comments.reduce((n, c) => n + c.text.length, text.length);
    if (cur.comments.length >= THREAD_COMMENT_LIMIT || size > THREAD_TEXT_LIMIT) throw new CoreError("too_large", "this comment thread is full; start a new one");
    insertComment(db, threadId, author, text, ctx.now, requestId);
    const delivery = author === HUMAN && cur.delivery !== "draft" ? "draft" : cur.delivery;
    db.query("UPDATE canvas_threads SET rev = rev + 1, updated_at = ?, delivery = ? WHERE id = ?").run(ctx.now, delivery, threadId);
    return load(db, threadId);
  }).immediate();
}

/** Closes open threads whose author is gone: each gets one comment from pacer saying why, and ends resolved. Their text stays. Returns the ids changed. */
export function dismissThreads(ctx: Ctx, threadIds: string[], reason: string): string[] {
  const db = canvasDatabase(ctx);
  return db.transaction((): string[] => {
    const done: string[] = [];
    for (const id of threadIds) {
      const cur = db.query<{ state: string }, [string]>("SELECT state FROM canvas_threads WHERE id = ?").get(id);
      if (!cur || cur.state === "resolved") continue;
      insertComment(db, id, "pacer", reason, ctx.now);
      db.query("UPDATE canvas_threads SET state = 'resolved', rev = rev + 1, updated_at = ? WHERE id = ?").run(ctx.now, id);
      done.push(id);
    }
    return done;
  }).immediate();
}

/**
 * `addressed` needs the revision that addresses it; `by` is recorded as the addresser. Other states clear that
 * record. While a sent comment is not known to have reached the agent, the thread stays queued: repeating
 * one it has is better than losing one it has not.
 */
export function setThreadState(ctx: Ctx, threadId: string, state: ThreadState, by: string, opts: { revision?: string; expectRev?: number } = {}): Thread {
  if (!THREAD_STATES.includes(state)) throw new CoreError("invalid_input", `unknown thread state ${String(state)}`);
  checkAuthor(by);
  if (by !== HUMAN && state !== "addressed") {
    throw new CoreError("not_allowed", "Resolving or reopening a comment thread is for the person; agents can only mark it addressed.");
  }
  if (state === "addressed" && !opts.revision) throw new CoreError("invalid_input", "marking a thread addressed needs the revision that addresses it");
  const db = canvasDatabase(ctx);
  return db.transaction((): Thread => {
    const cur = load(db, threadId);
    checkRev(cur, opts.expectRev);
    if (by !== HUMAN && cur.state === "resolved") throw new CoreError("not_allowed", "The person resolved this comment thread.");
    const addressed = state === "addressed";
    // An agent cannot have addressed what the person has not sent yet, or what has not reached it.
    const missed = addressed && by !== HUMAN && markReceived(ctx, threadId, by);
    const unsettled = by !== HUMAN && (cur.delivery === "draft" || missed && cur.delivery === "queued");
    // Already on their way to the agent (a wait returned them, or they are being sent), they end `addressed`, not `delivered`.
    const onTheWay = missed ? db.query<{ id: string }, [string, string]>(
      `SELECT b.id FROM canvas_batches b JOIN canvas_threads t ON t.batch_id = b.id WHERE t.id = ? AND b.state = 'queued' AND (b.claimed_at IS NOT NULL
       OR EXISTS (SELECT 1 FROM canvas_attachments a WHERE a.project_id = b.project_id AND a.view = b.view AND a.lease = b.handed_to AND a.participant = ?))`,
    ).get(threadId, by)?.id ?? null : null;
    db.query("UPDATE canvas_threads SET state = ?, delivery = ?, addressed_by = ?, addressed_revision = ?, addressed_batch = ?, rev = rev + 1, updated_at = ? WHERE id = ?")
      .run(state, addressed && !unsettled ? "addressed" : cur.delivery, addressed ? by : null, addressed ? opts.revision! : null, onTheWay, ctx.now, threadId);
    return load(db, threadId);
  }).immediate();
}

/**
 * Sets the delivery state of several threads at once and returns the ids it changed. Unknown ids,
 * and threads that do not match `from` or `ofBatch`, are ignored; each changed thread's revision moves.
 * `sentTo` records the recipient, `batch` the batch that now carries the thread. Past `draft`, the
 * thread's comments were sent; from `delivered` on, they reached the agent. A thread the agent addressed
 * while its batch was on the way becomes `addressed` instead of `delivered`.
 */
export function setDelivery(ctx: Ctx, threadIds: string[], state: DeliveryState, opts: { from?: DeliveryState; ofBatch?: string; sentTo?: string; batch?: string } = {}): string[] {
  if (!DELIVERY_STATES.includes(state)) throw new CoreError("invalid_input", `unknown delivery state ${String(state)}`);
  const db = canvasDatabase(ctx);
  const sent = state !== "draft", delivered = state === "delivered" || state === "read" ? 1 : 0;
  return db.transaction(() => threadIds.filter(id => {
    const changed = db.query(
      `UPDATE canvas_threads SET delivery = CASE WHEN ?1 = 'delivered' AND state = 'addressed' AND addressed_batch = batch_id THEN 'addressed' ELSE ?1 END, sent_to = COALESCE(?2, sent_to), batch_id = COALESCE(?3, batch_id), rev = rev + 1, updated_at = ?4
       WHERE id = ?5 AND (?6 IS NULL OR delivery = ?6) AND (?7 IS NULL OR batch_id = ?7)`,
    ).run(state, opts.sentTo ?? null, opts.batch ?? null, ctx.now, id, opts.from ?? null, opts.ofBatch ?? null).changes > 0;
    if (changed && sent) db.query("UPDATE canvas_comments SET sent = 1, delivered = MAX(delivered, ?) WHERE thread_id = ?").run(delivered, id);
    if (changed && opts.batch) db.query("UPDATE canvas_comments SET batch_id = ? WHERE thread_id = ? AND delivered = 0").run(opts.batch, id);
    return changed;
  })).immediate();
}

/** Threads of a project, oldest first, with their comments in order. */
export function listThreads(ctx: Ctx, projectId: string, filter: { board?: string; state?: ThreadState; delivery?: DeliveryState } = {}): Thread[] {
  const db = canvasDatabase(ctx);
  const where = ["project_id = ?"];
  const args: string[] = [projectId];
  if (filter.board !== undefined) { where.push("board = ?"); args.push(filter.board); }
  if (filter.state !== undefined) { where.push("state = ?"); args.push(filter.state); }
  if (filter.delivery !== undefined) { where.push("delivery = ?"); args.push(filter.delivery); }
  const rows = db.query<RawThread, string[]>(`SELECT * FROM canvas_threads WHERE ${where.join(" AND ")} ORDER BY rowid`).all(...args);
  const byThread = new Map<string, Comment[]>();
  for (const c of db.query<RawComment, [string]>(
    `SELECT c.id, c.thread_id, c.author, c.text, c.at, c.revision, c.sent, c.delivered FROM canvas_comments c
     JOIN canvas_threads t ON t.id = c.thread_id WHERE t.project_id = ? ORDER BY c.thread_id, c.seq`).all(projectId).map(toComment)) {
    const list = byThread.get(c.threadId);
    if (list) list.push(c); else byThread.set(c.threadId, [c]);
  }
  return rows.map(r => toThread(r, byThread.get(r.id) ?? []));
}

/** The comments.json document: every thread with its comments in order. */
export function exportThreads(ctx: Ctx, projectId: string): { version: 1; project: string; threads: Thread[] } {
  return { version: 1, project: projectId, threads: listThreads(ctx, projectId) };
}
