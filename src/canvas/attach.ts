// An agent attached to a canvas project view: one lease per (project, view). The holder is the
// lease, not the participant (two Claude Code sessions share one participant). Times are unix
// seconds from ctx.now. A lease not renewed for ATTACH_STALE_S is stale and a new attach replaces it.
import { existsSync } from "node:fs";
import { randomBytes } from "node:crypto";
import { CoreError } from "../core/errors";
import { readTask } from "../tasks/store";
import type { Ctx } from "../types";
import { canvasDatabase } from "./store";

export const ATTACH_STALE_S = 60;
const BASE32 = "abcdefghijklmnopqrstuvwxyz234567";

export interface Attachment {
  projectId: string; view: string; kind: "task" | "session"; ref: string; participant: string;
  lease: string; hookFamily: "claude-code" | "codex" | null; taskId: string | null;
  attachedAt: number; lastSeenAt: number; waitingUntil: number | null;
}
export interface AttachWho { kind: "task" | "session"; ref: string; participant: string }
/** What the holder is doing now; only for a `task` holder. */
export interface HolderState { taskState: string | null; worktreeExists: boolean }
export interface AttachmentInfo extends Attachment { stale: boolean; holder: HolderState | null }

type Raw = {
  project_id: string; view: string; lease: string; participant: string; task_id: string | null; hook_family: string | null;
  kind: string; ref: string; attached_at: number; last_seen_at: number; waiting_until: number | null;
};
const toAttachment = (r: Raw): Attachment => ({
  projectId: r.project_id, view: r.view, kind: r.kind === "task" ? "task" : "session", ref: r.ref, participant: r.participant,
  lease: r.lease, hookFamily: r.hook_family === "claude-code" || r.hook_family === "codex" ? r.hook_family : null,
  taskId: r.task_id, attachedAt: r.attached_at, lastSeenAt: r.last_seen_at, waitingUntil: r.waiting_until,
});

export const hookFamilyOf = (participant: string): "claude-code" | "codex" | null =>
  participant.startsWith("external:claude-code") ? "claude-code" : participant.startsWith("external:codex") ? "codex" : null;

const isStale = (a: { lastSeenAt: number }, now: number): boolean => now - a.lastSeenAt >= ATTACH_STALE_S;
const newLease = (): string => {
  let id = "cat_";
  for (const byte of randomBytes(10)) id += BASE32[byte % 32];
  return id;
};

function row(ctx: Ctx, projectId: string, view: string): Raw | null {
  return canvasDatabase(ctx).query<Raw, [string, string]>("SELECT * FROM canvas_attachments WHERE project_id = ? AND view = ?").get(projectId, view);
}

/**
 * Attach as the holder of a view. Presenting the current `lease` renews it; otherwise a live
 * lease held by anyone (even the same participant) conflicts, and a stale one is replaced.
 */
export function attach(ctx: Ctx, projectId: string, view: string, who: AttachWho, lease?: string): Attachment {
  const db = canvasDatabase(ctx);
  if (!who.ref || !who.participant) throw new CoreError("invalid_input", "an attachment needs a holder ref and participant");
  return db.transaction((): Attachment => {
    const cur = row(ctx, projectId, view);
    if (cur) {
      if (lease !== undefined && lease === cur.lease) {
        db.query("UPDATE canvas_attachments SET last_seen_at = ? WHERE project_id = ? AND view = ?").run(ctx.now, projectId, view);
        return toAttachment({ ...cur, last_seen_at: ctx.now });
      }
      if (!isStale({ lastSeenAt: cur.last_seen_at }, ctx.now)) {
        const age = Math.max(0, Math.round(ctx.now - cur.attached_at));
        throw new CoreError("conflict", `view ${view} is attached by ${cur.participant} (lease held for ${age}s)`);
      }
    }
    const next: Raw = {
      project_id: projectId, view, lease: newLease(), participant: who.participant, task_id: who.kind === "task" ? who.ref : null,
      hook_family: hookFamilyOf(who.participant), kind: who.kind, ref: who.ref, attached_at: ctx.now, last_seen_at: ctx.now, waiting_until: null,
    };
    db.query(`INSERT OR REPLACE INTO canvas_attachments(project_id, view, lease, participant, task_id, hook_family, kind, ref, attached_at, last_seen_at, waiting_until)
      VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL)`).run(projectId, view, next.lease, next.participant, next.task_id, next.hook_family, next.kind, next.ref, ctx.now, ctx.now);
    return toAttachment(next);
  }).immediate();
}

function held(ctx: Ctx, projectId: string, view: string, lease: string): Raw | null {
  const cur = row(ctx, projectId, view);
  if (cur && cur.lease !== lease) throw new CoreError("not_allowed", `view ${view} is attached under a different lease`);
  return cur;
}

/** Release the view. A no-op when nothing is attached; refused when the lease is not the holder's. */
export function detach(ctx: Ctx, projectId: string, view: string, lease: string): void {
  if (!held(ctx, projectId, view, lease)) return;
  canvasDatabase(ctx).query("DELETE FROM canvas_attachments WHERE project_id = ? AND view = ?").run(projectId, view);
}

/** Keep the lease alive; the holder calls this at least every ATTACH_STALE_S. */
export function renew(ctx: Ctx, projectId: string, view: string, lease: string): Attachment {
  const cur = held(ctx, projectId, view, lease);
  if (!cur) throw new CoreError("conflict", `view ${view} is not attached`);
  canvasDatabase(ctx).query("UPDATE canvas_attachments SET last_seen_at = ? WHERE project_id = ? AND view = ?").run(ctx.now, projectId, view);
  return toAttachment({ ...cur, last_seen_at: ctx.now });
}

/** Record (or clear with null) that the holder waits for feedback until `until` (seconds). Also renews the lease. */
export function markWaiting(ctx: Ctx, projectId: string, view: string, lease: string, until: number | null): void {
  const cur = held(ctx, projectId, view, lease);
  if (!cur) throw new CoreError("conflict", `view ${view} is not attached`);
  canvasDatabase(ctx).query("UPDATE canvas_attachments SET waiting_until = ?, last_seen_at = ? WHERE project_id = ? AND view = ?").run(until, ctx.now, projectId, view);
}

/** The attachment and its holder's live state. A settled task keeps its row (no auto-detach). */
export function attachmentOf(ctx: Ctx, projectId: string, view: string): AttachmentInfo | null {
  const raw = row(ctx, projectId, view);
  if (!raw) return null;
  const a = toAttachment(raw);
  let holder: HolderState | null = null;
  if (a.taskId) {
    const t = readTask(ctx, a.taskId);
    holder = { taskState: t?.state ?? null, worktreeExists: !!t?.worktree && existsSync(t.worktree) };
  }
  return { ...a, stale: isStale(a, ctx.now), holder };
}

/** A project's attachments, one per view. */
export function listAttachments(ctx: Ctx, projectId: string): AttachmentInfo[] {
  return canvasDatabase(ctx).query<{ view: string }, [string]>("SELECT view FROM canvas_attachments WHERE project_id = ? ORDER BY view").all(projectId)
    .flatMap(r => attachmentOf(ctx, projectId, r.view) ?? []);
}

/** The views of a project a task holds: its own, and any pacer gave it with the comments on them. */
export function heldByTask(ctx: Ctx, projectId: string, taskId: string): Attachment[] {
  return canvasDatabase(ctx).query<Raw, [string, string]>("SELECT * FROM canvas_attachments WHERE project_id = ? AND task_id = ? ORDER BY view").all(projectId, taskId).map(toAttachment);
}

/** The attachment held under `lease` in this project, or null. */
export function attachmentByLease(ctx: Ctx, projectId: string, lease: string): Attachment | null {
  const raw = canvasDatabase(ctx).query<Raw, [string, string]>("SELECT * FROM canvas_attachments WHERE project_id = ? AND lease = ?").get(projectId, lease);
  return raw ? toAttachment(raw) : null;
}

/** What anyone may see of an attachment: everything but the lease, which is the holder's proof. */
export type PublicAttachment = Omit<AttachmentInfo, "lease"> & { waiting: boolean };
export function publicAttachment(a: AttachmentInfo, now: number): PublicAttachment {
  const { lease: _, ...rest } = a;
  return { ...rest, waiting: isWaiting(a, now) };
}

/** Waiting counts only while the wait is unexpired and the holder is still renewing. */
export function isWaiting(a: Pick<Attachment, "waitingUntil" | "lastSeenAt">, now: number): boolean {
  return a.waitingUntil !== null && now < Math.min(a.waitingUntil, a.lastSeenAt + ATTACH_STALE_S);
}
