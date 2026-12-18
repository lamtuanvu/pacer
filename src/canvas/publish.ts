// Entity events for comment threads and attachments (canvas_comment, canvas_attachment). Values are
// read under the publish lock, so a slower publisher never appends an older state after a newer one
// (ruling R21). A thread is published only when its revision moved since it last was, so a delivery
// retry that changed nothing is silent. Anything on this machine that reads pacer's events sees them, agents
// included, so they carry what agents may see: the app reads the person's unsent comments with a list. Attachment values never carry the lease.
import type { EntityData, OutboxEvent } from "../link/envelope";
import { publish } from "../link/publish";
import type { SpawnRunner } from "../tasks/api";
import type { Ctx } from "../types";
import { attachmentOf, listAttachments, publicAttachment } from "./attach";
import { agentThread, getThread, type Thread } from "./comments";
import { deliverDeps, deliveryTick, type DeliverDeps } from "./deliver";
import { canvasDatabase, canvasInUse } from "./store";

const entity = (data: EntityData): OutboxEvent => ({ type: "entity", data });

function attachmentEvent(ctx: Ctx, projectId: string, view: string): OutboxEvent {
  const id = `${projectId}/${view}`, a = attachmentOf(ctx, projectId, view);
  return entity(a ? { kind: "canvas_attachment", id, value: publicAttachment(a, ctx.now) } : { kind: "canvas_attachment", id, removed: true });
}

/** `unsent` counts the comments left out; a thread never sent has no content at all. */
function threadValue(t: Thread) {
  const seen = agentThread(t);
  if (!seen) return { id: t.id, projectId: t.projectId, state: t.state, delivery: t.delivery, rev: t.rev };
  const unsent = t.comments.length - seen.comments.length;
  return { ...seen, ...(unsent ? { unsent } : {}) };
}

export async function publishAttachment(ctx: Ctx, projectId: string, view: string): Promise<void> {
  await publish(ctx, () => [attachmentEvent(ctx, projectId, view)]);
}

/** Threads of open projects whose current revision was not published yet; only `ids` when given. */
function unpublished(ctx: Ctx, ids: string[] | null): string[] {
  return canvasDatabase(ctx).query<{ id: string }, [string | null]>(
    `SELECT t.id FROM canvas_threads t JOIN canvas_projects p ON p.id = t.project_id
     WHERE t.rev > t.published_rev AND p.token IS NOT NULL AND (?1 IS NULL OR t.id IN (SELECT value FROM json_each(?1))) ORDER BY t.rowid`,
  ).all(ids && JSON.stringify(ids)).map(r => r.id);
}

/** Publishes the threads that changed (all of them with no `ids`). What could not be published stays due. */
export async function publishThreads(ctx: Ctx, ids: string[] | null = null): Promise<void> {
  if (!unpublished(ctx, ids).length) return;
  const mark = (id: string, rev: number) => canvasDatabase(ctx).query("UPDATE canvas_threads SET published_rev = ? WHERE id = ?").run(rev, id);
  const taken: string[] = [];
  const report = await publish(ctx, () => {
    const threads = unpublished(ctx, ids).flatMap(id => getThread(ctx, id) ?? []);
    for (const t of threads) { mark(t.id, t.rev); taken.push(t.id); }
    // A delivery that started a task also attached it to the view.
    const held = new Map<string, OutboxEvent>();
    for (const t of threads) {
      if (!t.sentTo?.startsWith("task:")) continue;
      for (const a of listAttachments(ctx, t.projectId)) {
        if (a.participant === t.sentTo) held.set(`${a.projectId}/${a.view}`, attachmentEvent(ctx, a.projectId, a.view));
      }
    }
    return [...threads.map(t => entity({ kind: "canvas_comment", id: t.id, value: threadValue(t) })), ...held.values()];
  });
  if (report.errors.length) for (const id of taken) mark(id, -1);
}

/** A delivery's `changed` hook, and `done` to wait until what it reported is published. */
export function commentChanges(): { changed: NonNullable<DeliverDeps["changed"]>; done(): Promise<void> } {
  // Only noted here: the hook may run inside a store transaction, where taking the publish lock could deadlock.
  const ids = new Set<string>();
  let at: Ctx | null = null;
  return {
    changed: (ctx, _projectId, threadIds) => { at = ctx; for (const id of threadIds) ids.add(id); },
    done: async () => { if (at) await publishThreads(at, [...ids]); },
  };
}

/** The background worker's turn: retries queued batches, then publishes what is still due. No caller, so it never starts a task. */
export async function canvasDeliveryTick(ctx: Ctx, spawnRunner?: SpawnRunner, deps: Partial<DeliverDeps> = {}): Promise<void> {
  // Nothing can be queued or unpublished in a home that never used the canvas, and the tick would create its tables.
  if (!canvasInUse(ctx)) return;
  const changes = commentChanges();
  try {
    await deliveryTick(ctx, { ...deliverDeps({ caller: "broker", spawnRunner, changed: changes.changed }), ...deps });
  } finally {
    await changes.done();
    await publishThreads(ctx);
  }
}
