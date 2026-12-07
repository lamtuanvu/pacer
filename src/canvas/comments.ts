// Comment threads on canvas boards (phase 2). Stored in the task store beside the phase 1
// tables. Times here are unix SECONDS (ctx.now), like messaging and attention. Comment writes
// never bump the project revision (the project rev tracks the canvas index only).
import { randomBytes } from "node:crypto";
import { CoreError } from "../core/errors";
import type { Ctx } from "../types";
import type { Anchor } from "./anchor";
import { canvasDatabase, getProject } from "./store";

export type { Anchor } from "./anchor";
export type ThreadState = "open" | "addressed" | "resolved";
export type DeliveryState = "draft" | "queued" | "delivered" | "read" | "addressed";
/** `author` is a participant id. */
export interface Comment { id: string; threadId: string; author: string; text: string; at: number; revision?: string }
export interface Thread {
  id: string; projectId: string; anchor: Anchor; state: ThreadState; delivery: DeliveryState;
  addressedBy?: string; addressedRevision?: string; comments: Comment[]; rev: number; createdAt: number; updatedAt: number;
}

export const COMMENT_TEXT_LIMIT = 4000;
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
  addressed_by: string | null; addressed_revision: string | null; rev: number; created_at: number; updated_at: number;
};
type RawComment = { id: string; thread_id: string; author: string; text: string; at: number; revision: string | null };

const toComment = (r: RawComment): Comment => ({
  id: r.id, threadId: r.thread_id, author: r.author, text: r.text, at: r.at, ...(r.revision !== null ? { revision: r.revision } : {}),
});
const toThread = (r: RawThread, comments: Comment[]): Thread => ({
  id: r.id, projectId: r.project_id, anchor: JSON.parse(r.anchor) as Anchor, state: r.state, delivery: r.delivery,
  ...(r.addressed_by !== null ? { addressedBy: r.addressed_by } : {}),
  ...(r.addressed_revision !== null ? { addressedRevision: r.addressed_revision } : {}),
  comments, rev: r.rev, createdAt: r.created_at, updatedAt: r.updated_at,
});

function checkText(text: string): void {
  if (typeof text !== "string" || text.trim() === "") throw new CoreError("invalid_input", "a comment needs text");
  if (text.length > COMMENT_TEXT_LIMIT) throw new CoreError("invalid_input", `a comment is limited to ${COMMENT_TEXT_LIMIT} characters`);
}
function checkAuthor(author: string): void {
  if (typeof author !== "string" || author === "") throw new CoreError("invalid_input", "a comment needs an author");
}
function checkAnchor(a: Anchor): void {
  const bad = (m: string) => new CoreError("invalid_input", `anchor ${m}`);
  if (!a || typeof a !== "object") throw bad("is required");
  for (const k of ["board", "view", "file"] as const) if (typeof a[k] !== "string" || a[k] === "") throw bad(`needs ${k}`);
  for (const k of ["boardX", "boardY"] as const) if (typeof a[k] !== "number" || !Number.isFinite(a[k])) throw bad(`needs a finite ${k}`);
  for (const k of ["relX", "relY"] as const) if (a[k] !== undefined && (typeof a[k] !== "number" || !Number.isFinite(a[k]))) throw bad(`${k} must be a finite number`);
  for (const k of ["selector", "text"] as const) if (a[k] !== undefined && typeof a[k] !== "string") throw bad(`${k} must be a string`);
}

function load(db: ReturnType<typeof canvasDatabase>, id: string): Thread {
  const row = db.query<RawThread, [string]>("SELECT * FROM canvas_threads WHERE id = ?").get(id);
  if (!row) throw new CoreError("not_found", `unknown comment thread ${id}`);
  return toThread(row, commentsOf(db, id));
}
function commentsOf(db: ReturnType<typeof canvasDatabase>, threadId: string): Comment[] {
  return db.query<RawComment, [string]>("SELECT id, thread_id, author, text, at, revision FROM canvas_comments WHERE thread_id = ? ORDER BY seq").all(threadId).map(toComment);
}
function insertComment(db: ReturnType<typeof canvasDatabase>, threadId: string, author: string, text: string, at: number): void {
  const seq = db.query<{ n: number }, [string]>("SELECT COALESCE(MAX(seq), 0) + 1 AS n FROM canvas_comments WHERE thread_id = ?").get(threadId)!.n;
  db.query("INSERT INTO canvas_comments(id, thread_id, author, text, at, revision, seq) VALUES(?,?,?,?,?,NULL,?)").run(newCommentId(), threadId, author, text, at, seq);
}
function checkRev(t: Thread, expectRev: number | undefined): void {
  if (expectRev !== undefined && t.rev !== expectRev) throw new CoreError("conflict", `comment thread ${t.id} is at revision ${t.rev}, not ${expectRev}`);
}

/** A new open draft thread with its first comment. Does not move the project revision. */
export function addThread(ctx: Ctx, projectId: string, anchor: Anchor, text: string, author: string): Thread {
  checkAnchor(anchor);
  checkText(text);
  checkAuthor(author);
  if (!getProject(ctx, projectId)) throw new CoreError("not_found", `unknown canvas project ${projectId}`);
  const db = canvasDatabase(ctx);
  return db.transaction((): Thread => {
    const id = newThreadId();
    db.query(`INSERT INTO canvas_threads(id, project_id, view, file, board, anchor, state, delivery, addressed_by, addressed_revision, rev, created_at, updated_at)
      VALUES(?,?,?,?,?,?,'open','draft',NULL,NULL,0,?,?)`)
      .run(id, projectId, anchor.view, anchor.file, anchor.board, JSON.stringify(anchor), ctx.now, ctx.now);
    insertComment(db, id, author, text, ctx.now);
    return load(db, id);
  }).immediate();
}

/**
 * Appends a comment and bumps the thread revision. A human reply on a thread already past
 * `draft` puts it back to `draft` (it has new content to send); an agent reply leaves delivery alone.
 */
export function replyThread(ctx: Ctx, threadId: string, text: string, author: string, expectRev?: number): Thread {
  checkText(text);
  checkAuthor(author);
  const db = canvasDatabase(ctx);
  return db.transaction((): Thread => {
    const cur = load(db, threadId);
    checkRev(cur, expectRev);
    insertComment(db, threadId, author, text, ctx.now);
    const delivery = author === HUMAN && cur.delivery !== "draft" ? "draft" : cur.delivery;
    db.query("UPDATE canvas_threads SET rev = rev + 1, updated_at = ?, delivery = ? WHERE id = ?").run(ctx.now, delivery, threadId);
    return load(db, threadId);
  }).immediate();
}

/** `addressed` needs the revision that addresses it; `by` is recorded as the addresser. Other states clear that record. */
export function setThreadState(ctx: Ctx, threadId: string, state: ThreadState, by: string, opts: { revision?: string; expectRev?: number } = {}): Thread {
  if (!THREAD_STATES.includes(state)) throw new CoreError("invalid_input", `unknown thread state ${String(state)}`);
  checkAuthor(by);
  if (state === "addressed" && !opts.revision) throw new CoreError("invalid_input", "marking a thread addressed needs the revision that addresses it");
  const db = canvasDatabase(ctx);
  return db.transaction((): Thread => {
    const cur = load(db, threadId);
    checkRev(cur, opts.expectRev);
    const addressed = state === "addressed";
    db.query("UPDATE canvas_threads SET state = ?, addressed_by = ?, addressed_revision = ?, rev = rev + 1, updated_at = ? WHERE id = ?")
      .run(state, addressed ? by : null, addressed ? opts.revision! : null, ctx.now, threadId);
    return load(db, threadId);
  }).immediate();
}

/** Sets the delivery state of several threads at once. Unknown ids are ignored; the thread revision does not move. */
export function setDelivery(ctx: Ctx, threadIds: string[], state: DeliveryState): void {
  if (!DELIVERY_STATES.includes(state)) throw new CoreError("invalid_input", `unknown delivery state ${String(state)}`);
  const db = canvasDatabase(ctx);
  db.transaction(() => {
    for (const id of threadIds) db.query("UPDATE canvas_threads SET delivery = ?, updated_at = ? WHERE id = ?").run(state, ctx.now, id);
  }).immediate();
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
  return rows.map(r => toThread(r, commentsOf(db, r.id)));
}

/** The comments.json document: every thread with its comments in order. */
export function exportThreads(ctx: Ctx, projectId: string): { version: 1; project: string; threads: Thread[] } {
  return { version: 1, project: projectId, threads: listThreads(ctx, projectId) };
}
