// The design canvas's comment and attachment operations (phase 2, v3 only). Threads live in
// src/canvas/comments.ts, attachments in attach.ts, delivery in deliver.ts; this file decides who may
// call what, and publishes canvas_comment and canvas_attachment events.
//
// Authority: adding, sending, resolving and reopening are the person's. Delivery always speaks as the
// person, so nothing here reaches it for another caller. An executor sees threads on the base view and
// its own task's view of projects in its worktree, and those pacer brought to it from another view, and acts
// on those no other agent holds. The holder of
// an attachment proves it with its lease (two sessions of one agent share a participant) and its
// participant; only canvas.attach ever returns the lease. To anyone but the person, comments not sent yet
// do not exist.
import { z } from "zod";
import type { OpDef, OpDeps } from "./ops";
import { assertCanvasCall, boardId, op, projectId, requireProject, seesThread, seesView, sentToCaller, view, type Access } from "./ops-canvas";
import type { Ctx } from "../types";
import { CoreError } from "../core/errors";
import { callerParticipant } from "../messaging/participants";
import { byRequest } from "../messaging/store";
import { readMessages } from "../messaging/turns";
import { anchorSchema } from "../canvas/anchor";
import { attach, attachmentByLease, attachmentOf, detach, heldByTask, listAttachments, markWaiting, type Attachment } from "../canvas/attach";
import {
  addThread, agentThread, COMMENT_TEXT_LIMIT, getThread, listThreads, PROJECT_THREAD_LIMIT, replyThread, setDelivery, setThreadState, type Thread,
} from "../canvas/comments";
import { confirmComments, deliverDeps, handOverId, sendBatch, sendThreads, sendToNewAgent, takeComments, type Batch, type DeliverDeps } from "../canvas/deliver";
import { commentChanges, publishAttachment, publishThreads } from "../canvas/publish";
import { projectState } from "../canvas/scan";
import { canvasDatabase, getProject, listApprovals, listRevisions } from "../canvas/store";

const threadId = z.string().regex(/^cth_[a-z2-7]{10}$/);
const lease = z.string().regex(/^cat_[a-z2-7]{10}$/);
/** Batch ids joined with "."; long enough for a project's every thread sent on its own. */
const handOver = z.string().max(32_000).regex(/^cbt_[a-z2-7]{10}(\.cbt_[a-z2-7]{10})*$/);
const revision = z.string().regex(/^[0-9a-f]{64}$/);
const text = z.string().min(1).max(COMMENT_TEXT_LIMIT);
const expectRev = z.number().int().nonnegative();
/** Made by the client, once per comment: a call repeated because its answer was lost stores nothing more. */
const requestId = z.string().min(1).max(128);

const PAGE = 500;
const WAIT_POLL_MS = 500;
/** An agent needs one; a few more cover calls whose client went away unnoticed. */
const WAITS_PER_LEASE = 4;
/** Well inside ATTACH_STALE_S, so a waiting holder never goes stale. */
const WAIT_RENEW_MS = 30_000;
const PERSON = "human";

/** Resolves after `ms`, or as soon as the signal aborts. */
const sleep = (ms: number, signal?: AbortSignal) => new Promise<void>(resolve => {
  if (signal?.aborted) return resolve();
  const done = () => { clearTimeout(timer); signal?.removeEventListener("abort", done); resolve(); };
  const timer = setTimeout(done, ms);
  signal?.addEventListener("abort", done, { once: true });
});
/** A long call's context at the present time. */
const atNow = (ctx: Ctx): Ctx => ({ ...ctx, now: ctx.clock?.() ?? Date.now() / 1000 });

/** The thread as the caller sees it; null when they do not see it at all. */
const shown = (t: Thread, me: string): Thread | null => me === PERSON ? t : agentThread(t);

/** The ends of the waits running in this process, by lease: an agent may have several calls open on one. */
const waiting = new Map<string, number[]>();
/** Adds a wait. `last` is when the lease's last one ends, null once none is left. */
function waitsOn(leaseId: string, until: number): { last(): number | null; end(): void } {
  const ends = () => waiting.get(leaseId) ?? [];
  waiting.set(leaseId, [...ends(), until]);
  return {
    last: () => ends().length ? Math.max(...ends()) : null,
    end: () => {
      const left = ends().toSpliced(ends().indexOf(until), 1);
      if (left.length) waiting.set(leaseId, left); else waiting.delete(leaseId);
    },
  };
}

function callerSees(ctx: Ctx, access: Access): (t: Thread) => boolean {
  const held = access.taskId === null ? [] : heldByTask(ctx, access.project.id, access.taskId).map(a => a.view);
  return t => seesThread(ctx, access, t.anchor.view, t.sentTo, () => held.includes(t.anchor.view));
}

/** A thread the caller may see, in an open project. */
function requireThread(ctx: Ctx, id: string, me: string): { thread: Thread; access: Access } {
  const thread = getThread(ctx, id);
  if (!thread) throw new CoreError("not_found", `unknown comment thread ${id}`);
  const access = requireProject(ctx, thread.projectId);
  if (!callerSees(ctx, access)(thread) || !shown(thread, me)) throw new CoreError("not_found", `unknown comment thread ${id}`);
  return { thread, access };
}

/** An executor answers threads on its own view, threads sent to it, and base threads while no other agent holds base. */
function assertActs(ctx: Ctx, access: Access, thread: Thread): void {
  if (access.taskId === null || thread.anchor.view === access.view || sentToCaller(ctx, access, thread.sentTo)) return;
  const holder = attachmentOf(ctx, thread.projectId, thread.anchor.view);
  if (holder ? holder.taskId !== access.taskId : thread.sentTo !== undefined) {
    throw new CoreError("not_allowed", `comment thread ${thread.id} belongs to another agent`);
  }
}

/** The lease alone is not enough: the caller must also be the participant that attached. */
const isHolder = (a: Attachment, me: string): boolean => a.participant === me;

function requireHeld(ctx: Ctx, projectId: string, leaseId: string, me: string, wanted?: string): Attachment {
  const a = attachmentByLease(ctx, projectId, leaseId);
  if (!a || !isHolder(a, me) || wanted !== undefined && a.view !== wanted) {
    throw new CoreError("not_allowed", "You are not attached under this lease.", "Attach with canvas.attach and pass the lease it returns.");
  }
  return a;
}

/** The attachment the caller holds under the lease it passed. A task is known by its identity and needs none: all of its own. */
function heldBy(ctx: Ctx, projectId: string, leaseId: string | undefined, me: string): Attachment[] {
  return listAttachments(ctx, projectId).filter(a => isHolder(a, me) && (me.startsWith("task:") || a.lease === leaseId));
}

/** Settles comments a wait handed to this holder and it now has: they become read. Returns their ids. */
function confirmReceived(ctx: Ctx, held: Attachment, seen: { handOver?: string; threadIds?: string[] }): string[] {
  const got: string[] = [];
  confirmComments(ctx, held.projectId, held.view, held.lease, seen, { changed: (_c, _p, ids) => { got.push(...ids); } });
  setDelivery(ctx, got, "read", { from: "delivered" });
  return got;
}

/**
 * The agent received these threads: those delivered to it become `read`, and a delivery message all
 * of whose threads are among them is read too, so a hook or the next turn does not repeat it (M3).
 */
function markReceived(ctx: Ctx, projectId: string, participant: string, threads: Thread[]): void {
  const delivered = threads.filter(t => t.sentTo === participant && t.delivery === "delivered").map(t => t.id);
  setDelivery(ctx, delivered, "read", { from: "delivered" });
  const seen = new Set(threads.map(t => t.id));
  const batches = canvasDatabase(ctx).query<{ id: string; thread_ids: string }, [string, string, string]>(
    `SELECT id, thread_ids FROM canvas_batches WHERE project_id = ? AND target = ? AND state IN ('queued', 'delivered')
     AND EXISTS (SELECT 1 FROM json_each(thread_ids) j WHERE j.value IN (SELECT value FROM json_each(?)))`,
  ).all(projectId, participant, JSON.stringify([...seen]));
  const messages = batches.filter(b => (JSON.parse(b.thread_ids) as string[]).every(id => seen.has(id)))
    .flatMap(b => byRequest(ctx, PERSON, `canvas:${b.id}`) ?? []).filter(m => m.to === participant && m.status !== "read");
  if (messages.length) readMessages(ctx, participant, messages.map(m => m.id));
}

const reread = (ctx: Ctx, threads: Thread[], me: string): Thread[] => threads.flatMap(t => {
  const now = getThread(ctx, t.id);
  return (now && shown(now, me)) ?? [];
});

/** Runs a delivery for the person and publishes what it changed. Delivery itself does not check the caller. */
async function deliver<T>(me: string, deps: OpDeps, run: (d: DeliverDeps) => Promise<T>): Promise<T> {
  if (me !== PERSON) throw new CoreError("not_allowed", "Sending comments to an agent is for the person.");
  const changes = commentChanges();
  try {
    return await run(deliverDeps({ caller: me, startTasks: true, spawnRunner: deps.spawnRunner, changed: changes.changed }));
  } finally {
    await changes.done();
  }
}

/** In a project that sends as the person writes, sends the thread. The comment is saved already, so a refusal leaves it a draft. */
async function sendAsWritten(ctx: Ctx, me: string, thread: Thread, deps: OpDeps): Promise<{ thread: Thread; batch?: Batch }> {
  let batch: Batch | undefined;
  if (me === PERSON && thread.delivery === "draft" && getProject(ctx, thread.projectId)?.sendMode === "immediate") {
    try {
      [batch] = await deliver(me, deps, d => sendThreads(ctx, thread.projectId, [thread.id], d));
    } catch (e) {
      if (!(e instanceof CoreError)) throw e;
    }
  }
  await publishThreads(ctx, [thread.id]);
  return { thread: shown(getThread(ctx, thread.id) ?? thread, me) ?? thread, ...(batch ? { batch } : {}) };
}

export const canvasCommentOps: Record<string, OpDef> = {
  "canvas.attach": op({
    description: "Attach the calling agent to a view of a canvas project (default: the caller's own view, else base), so the person's comments reach it. Returns the attachment with its lease, which canvas.comment.wait and canvas.detach take; attaching again with the lease renews it. A view held by a live attachment returns conflict; one not renewed for 60 s is replaced. Executors attach only to their own view.",
    params: z.object({ id: projectId, view: view.optional(), lease: lease.optional() }),
    handler: async (ctx, p, deps) => {
      const access = requireProject(ctx, p.id);
      const me = callerParticipant(ctx, deps).id;
      const isTask = me.startsWith("task:");
      if (!isTask && !me.startsWith("external:")) throw new CoreError("not_allowed", "Only an agent attaches to a canvas project.");
      const wanted = p.view ?? access.view;
      if (access.taskId !== null && wanted !== access.view) throw new CoreError("not_allowed", `An executor attaches only to its own view, ${access.view}.`);
      if (wanted !== access.view && !projectState(ctx, p.id).views.some(v => v.view === wanted)) throw new CoreError("not_found", `unknown view ${wanted}`);
      if (p.lease !== undefined && attachmentByLease(ctx, p.id, p.lease)) requireHeld(ctx, p.id, p.lease, me);
      const attachment = attach(ctx, p.id, wanted, { kind: isTask ? "task" : "session", ref: isTask ? me.slice("task:".length) : me, participant: me }, p.lease);
      await publishAttachment(ctx, p.id, wanted);
      return { attachment };
    },
  }),
  "canvas.detach": op({
    description: "Release the caller's attachment. Takes the lease canvas.attach returned; a lease that is no longer held is not an error.",
    params: z.object({ id: projectId, lease, view: view.optional() }),
    handler: async (ctx, p, deps) => {
      requireProject(ctx, p.id);
      const me = callerParticipant(ctx, deps).id;
      if (!attachmentByLease(ctx, p.id, p.lease)) return { detached: false };
      const held = requireHeld(ctx, p.id, p.lease, me, p.view);
      detach(ctx, p.id, held.view, p.lease);
      await publishAttachment(ctx, p.id, held.view);
      return { detached: true };
    },
  }),
  "canvas.comment.list": op({
    description: "A canvas project's comment threads, oldest first, optionally only one board's, state's or delivery state's; more is true when threads follow (pass the last id as after). Threads delivered to the caller become read: a task is recognized by its identity, a session by the lease it passes. Listing also confirms the listed comments a wait handed to the caller. Agents see only comments the person has sent. Executors see threads on the base view and their own, and those sent to them from another.",
    params: z.object({
      id: projectId, board: boardId.optional(), state: z.enum(["open", "addressed", "resolved"]).optional(),
      delivery: z.enum(["draft", "queued", "delivered", "read", "addressed"]).optional(),
      lease: lease.optional(), after: threadId.optional(), limit: z.number().int().min(1).max(PAGE).optional(),
    }),
    handler: async (ctx, p, deps) => {
      const access = requireProject(ctx, p.id);
      const me = callerParticipant(ctx, deps).id;
      let all = listThreads(ctx, p.id, { board: p.board }).filter(callerSees(ctx, access)).flatMap(t => shown(t, me) ?? []);
      // The cursor is found before the state filters: reading a page may move its threads out of them.
      if (p.after !== undefined) {
        const at = all.findIndex(t => t.id === p.after);
        if (at < 0) throw new CoreError("not_found", `unknown comment thread ${p.after}`);
        all = all.slice(at + 1);
      }
      all = all.filter(t => (p.state === undefined || t.state === p.state) && (p.delivery === undefined || t.delivery === p.delivery));
      const limit = p.limit ?? PAGE;
      const page = all.slice(0, limit);
      const held = heldBy(ctx, p.id, p.lease, me);
      const reader = me.startsWith("task:") || held.length ? me : null;
      if (reader !== null && page.length) {
        for (const a of held) confirmReceived(ctx, a, { threadIds: page.map(t => t.id) });
        // A session's lease is for one view; another session of the same agent may hold another.
        markReceived(ctx, p.id, reader, me.startsWith("task:") ? page : page.filter(t => t.anchor.view === held[0]!.view));
        await publishThreads(ctx, page.map(t => t.id));
      }
      return { threads: reader === null ? page : reread(ctx, page, me), more: all.length > limit };
    },
  }),
  "canvas.comment.add": op({
    description: "Add a comment thread at a place on a board; only for the person. It stays a draft until canvas.comment.send, or is sent at once when the project's send_mode is immediate (batch then says how it was delivered). A call repeated with the same request_id, which the client makes, returns the thread it already added.",
    params: z.object({ id: projectId, anchor: anchorSchema, text, request_id: requestId.optional() }),
    handler: async (ctx, p, deps) => {
      assertCanvasCall(ctx, "canvas.comment.add", p, deps);
      requireProject(ctx, p.id);
      const board = projectState(ctx, p.id).boards.find(b => b.id === p.anchor.board && b.view === p.anchor.view);
      if (!board) throw new CoreError("not_found", `unknown board ${p.anchor.board} in view ${p.anchor.view}`);
      if (board.file !== p.anchor.file) throw new CoreError("invalid_input", `anchor.file: board ${board.id} is the file ${board.file}`);
      return sendAsWritten(ctx, PERSON, addThread(ctx, p.id, p.anchor, p.text, PERSON, p.request_id), deps);
    },
  }),
  "canvas.comment.reply": op({
    description: "Reply on a comment thread. The person's reply on a sent thread makes it a draft again (sent at once when the project's send_mode is immediate). An attached session passes its lease, which confirms it has the comments a wait handed over; a task needs none. Takes an optional expect_rev, the thread's revision. A call repeated with the same request_id, which the client makes, adds nothing.",
    params: z.object({ thread: threadId, text, lease: lease.optional(), expect_rev: expectRev.optional(), request_id: requestId.optional() }),
    handler: async (ctx, p, deps) => {
      const me = callerParticipant(ctx, deps).id;
      const { thread, access } = requireThread(ctx, p.thread, me);
      assertActs(ctx, access, thread);
      const replied = replyThread(ctx, p.thread, p.text, me, p.expect_rev, p.request_id);
      for (const a of heldBy(ctx, thread.projectId, p.lease, me)) confirmReceived(ctx, a, { threadIds: [p.thread] });
      return sendAsWritten(ctx, me, replied, deps);
    },
  }),
  "canvas.comment.setState": op({
    description: "Set a comment thread's state. Agents may only mark it addressed, naming as revision the content hash of a recorded revision of the thread's board; resolving and reopening are for the person. Takes an optional expect_rev, the thread's revision.",
    params: z.object({ thread: threadId, state: z.enum(["open", "addressed", "resolved"]), revision: revision.optional(), expect_rev: expectRev.optional() }),
    handler: async (ctx, p, deps) => {
      assertCanvasCall(ctx, "canvas.comment.setState", p, deps);
      const me = callerParticipant(ctx, deps).id;
      const { thread, access } = requireThread(ctx, p.thread, me);
      assertActs(ctx, access, thread);
      if (p.state !== "addressed" && p.revision !== undefined) throw new CoreError("invalid_input", "revision: only an addressed thread names a revision");
      if (p.state === "addressed") {
        if (p.revision === undefined) throw new CoreError("invalid_input", "revision: marking a thread addressed needs the revision that addresses it");
        // The scan records the file's current content, so an edit made just now counts.
        const boards = projectState(ctx, thread.projectId).boards.filter(b => b.id === thread.anchor.board && seesView(access, b.view));
        const files = new Set([thread.anchor.file, ...boards.map(b => b.file)]);
        const known = [...files].some(f => listRevisions(ctx, thread.projectId, f).some(r => r.hash === p.revision && seesView(access, r.view)));
        if (!known) throw new CoreError("invalid_input", `revision: not a recorded revision of board ${thread.anchor.board}`);
      }
      const changed = setThreadState(ctx, p.thread, p.state, me, { revision: p.revision, expectRev: p.expect_rev });
      await publishThreads(ctx, [p.thread]);
      return { thread: shown(changed, me) ?? changed };
    },
  }),
  "canvas.comment.send": op({
    description: "Send draft comment threads to the agent on their view; only for the person. Sends every unresolved draft, or only one view's or the named threads. new_agent starts a new task for them instead, also taking comments still queued for an agent that did not pick them up; they must then be on one view. Returns one batch per view with the path it took; a batch no agent can take now stays queued with the reason and is retried.",
    params: z.object({ id: projectId, view: view.optional(), threads: z.array(threadId).min(1).max(PROJECT_THREAD_LIMIT).optional(), new_agent: z.boolean().optional() }),
    handler: async (ctx, p, deps) => {
      assertCanvasCall(ctx, "canvas.comment.send", p, deps);
      requireProject(ctx, p.id);
      const all = listThreads(ctx, p.id);
      const unknown = p.threads?.find(id => !all.some(t => t.id === id));
      if (unknown) throw new CoreError("not_found", `unknown comment thread ${unknown}`);
      const sendable = (t: Thread) => t.state !== "resolved" && (t.delivery === "draft" || p.new_agent === true && t.delivery === "queued");
      const chosen = p.threads ? all.filter(t => p.threads!.includes(t.id)) : all.filter(t => sendable(t) && (p.view === undefined || t.anchor.view === p.view));
      if (!chosen.length) throw new CoreError("conflict", "there are no draft comments to send");
      const ids = chosen.map(t => t.id);
      const views = [...new Set(chosen.map(t => t.anchor.view))];
      if (p.new_agent && p.view === undefined && views.length > 1) throw new CoreError("invalid_input", `view: these comments are on several views (${views.join(", ")}); name the one to start an agent for`);
      const wanted = p.view ?? views[0]!;
      const batches = await deliver(callerParticipant(ctx, deps).id, deps, async d =>
        p.new_agent ? [await sendToNewAgent(ctx, p.id, wanted, ids, d)]
        : p.view !== undefined ? [await sendBatch(ctx, p.id, wanted, ids, d)]
        : sendThreads(ctx, p.id, ids, d));
      return { batches, threads: reread(ctx, chosen, PERSON) };
    },
  }),
  "canvas.comment.wait": op({
    description: "Wait for the person's comments; only for the attached caller, which passes its lease. Returns as soon as there are comments, with hand_over naming them, as soon as the person approves a board of the held views (approved lists them; stop then), or after timeout_s seconds (default 600, max 3000) with timedOut true. Pass hand_over back as confirm on the next wait to say they arrived (they become read); until they are confirmed, every wait returns them again at once. The canvas shows the agent as waiting meanwhile, and the lease is renewed. A task's wait returns the comments of every view it holds. A lease takes 4 waits at once; one more is a conflict.",
    params: z.object({ id: projectId, lease, view: view.optional(), confirm: handOver.nullish(), timeout_s: z.number().int().min(1).max(3000).optional() }),
    handler: async (ctx, p, deps) => {
      const timeoutS = p.timeout_s ?? 600;
      const until = Date.now() + timeoutS * 1000;
      // Checked again before each read: a closed project, an ended grant or a lost lease must not consume comments.
      const check = (c: Ctx): Attachment => {
        requireProject(c, p.id);
        return requireHeld(c, p.id, p.lease, callerParticipant(c, deps).id, p.view);
      };
      const start = atNow(ctx);
      const held = check(start);
      const waitingUntil = start.now + timeoutS, signal = ctx.operation?.signal;
      if ((waiting.get(p.lease)?.length ?? 0) >= WAITS_PER_LEASE) throw new CoreError("conflict", `This lease already has ${WAITS_PER_LEASE} waits open.`);
      const waits = waitsOn(p.lease, waitingUntil);
      // A task started for the comments of another view holds that view too.
      const views = (c: Ctx) => held.taskId === null ? [held] : heldByTask(c, p.id, held.taskId);
      let renewed = Date.now();
      // The boards of the held views, and their approvals now: a board the person approves during the wait ends it, so the agent stops.
      const mine = new Set(projectState(start, p.id).boards.filter(b => views(start).some(a => a.view === b.view)).map(b => b.id));
      const approvedBefore = listApprovals(start, p.id);
      const newlyApproved = (c: Ctx) => [...listApprovals(c, p.id)].filter(([board, hash]) => mine.has(board) && approvedBefore.get(board) !== hash).map(([board]) => board).sort();
      try {
        markWaiting(start, p.id, held.view, p.lease, waits.last());
        await publishAttachment(start, p.id, held.view);
        if (p.confirm) await publishThreads(start, views(start).flatMap(a => confirmReceived(start, a, { handOver: p.confirm! })));
        for (;;) {
          const c = atNow(ctx);
          check(c);
          // Nothing is handed to a caller that went away. No await between here and handOverId.
          if (signal?.aborted) throw new CoreError("conflict", "The caller stopped waiting.");
          const changes = commentChanges();
          const taken = views(c).flatMap(a => takeComments(c, p.id, a.view, a.lease, { changed: changes.changed }));
          const result = { participant: held.participant, threads: taken.flatMap(t => agentThread(t) ?? []), hand_over: handOverId(c, taken) };
          await changes.done();
          if (taken.length) return { ...result, timedOut: false };
          const approved = newlyApproved(c);
          if (approved.length) return { ...result, approved, timedOut: false };
          if (Date.now() >= until) return { ...result, timedOut: true };
          if (Date.now() - renewed >= WAIT_RENEW_MS) {
            renewed = Date.now();
            markWaiting(c, p.id, held.view, p.lease, waits.last()); // renews the lease too
            await publishAttachment(c, p.id, held.view);
          }
          await sleep(Math.min(WAIT_POLL_MS, Math.max(1, until - Date.now())), signal);
        }
      } finally {
        const c = atNow(ctx);
        const marked = waits.last();
        waits.end();
        // Only a mark of this process's waits: the lease may be gone, or another process may wait under it.
        const now = attachmentOf(c, p.id, held.view);
        if (now?.lease === p.lease && now.waitingUntil === marked && marked !== waits.last()) markWaiting(c, p.id, held.view, p.lease, waits.last());
        if (getProject(c, p.id)?.token) await publishAttachment(c, p.id, held.view);
      }
    },
  }),
};
