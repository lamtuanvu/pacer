// Sent comments that have not reached an agent. Derived from the stored batches, so one project view
// has at most one item however long it waits. The Rust twin is `canvas_delivery_items` in
// crates/read-model/src/attention.rs; the query and the words must match it.
import type { AttentionItem } from "../attention/types";
import { taskDatabase } from "../tasks/store";
import type { Ctx } from "../types";
import { line } from "./text";

export const DELIVERY_ATTENTION_S = 300;
/** Comments the view's holder was handed (takeComments): it may work a while before it confirms them. From the first hand-over to it. */
export const CONFIRM_ATTENTION_S = 1800;

/**
 * Batch `b` was handed to attachment `a`, the view's holder now, which may still confirm it. A task can only
 * in the attempt that took the comments, or while the person has not answered its question (`awaitsAnswer`
 * in tasks/types.ts); later, the usual delivery applies.
 */
export const HANDED = `a.project_id = b.project_id AND a.view = b.view AND a.lease = b.handed_to
    AND (a.task_id IS NULL OR EXISTS (SELECT 1 FROM tasks k WHERE k.id = a.task_id AND (k.state IN ('queued', 'running')
      OR k.state = 'needs_input' AND json_extract(k.record, '$.question') IS NOT NULL AND json_type(k.record, '$.question.answer') IS NULL
      AND json_extract(k.record, '$.retriedBy') IS NULL AND NOT COALESCE(json_extract(k.record, '$.dismissed'), 0))
      AND COALESCE(json_extract(k.record, '$.attemptStartedAt'), 0) <= b.handed_at))`;

const SQL = `SELECT b.project_id AS project, b.view AS view, p.name AS name, MIN(b.at) AS at, COUNT(DISTINCT t.id) AS n, MAX(b.target) AS holder,
    MIN(a.lease IS NOT NULL) AS handed
  FROM canvas_batches b JOIN canvas_projects p ON p.id = b.project_id
  JOIN canvas_threads t ON t.batch_id = b.id AND t.delivery = 'queued' AND t.state <> 'resolved'
  LEFT JOIN canvas_attachments a ON ${HANDED}
  WHERE b.state = 'queued' AND CASE WHEN a.lease IS NULL THEN ?1 - b.at >= ${DELIVERY_ATTENTION_S} ELSE ?1 - b.handed_at >= ${CONFIRM_ATTENTION_S} END
  GROUP BY b.project_id, b.view ORDER BY b.project_id, b.view`;

export function deriveCanvasAttention(ctx: Ctx): AttentionItem[] {
  const db = taskDatabase(ctx);
  // A read never creates the canvas tables.
  if (!db.query("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'canvas_batches'").get()) return [];
  return db.query<{ project: string; view: string; name: string; at: number; n: number; holder: string | null; handed: number }, [number]>(SQL).all(ctx.now).map(r => {
    const what = `${r.n} comment${r.n === 1 ? "" : "s"} on “${line(r.name, 80)}”${r.view === "base" ? "" : ` (${r.view})`}`;
    const [title, detail]: [string, string] = r.handed ? ["Design comments are not confirmed yet", `The agent has not confirmed ${what} yet.`]
      : r.holder ? ["Design comments are not picked up yet", `The agent has not picked up ${what} yet. pacer keeps trying.`]
      : ["Design comments are not delivered", `${what} did not reach an agent. pacer keeps trying.`];
    return {
      id: `canvas_delivery:${r.project}/${r.view}`, kind: "canvas_delivery", severity: "problem", repo: null,
      title, detail,
      raisedAt: r.at, since: r.at,
      actions: [{ label: "Open canvas", op: "ui.open", params: { view: "canvas", id: r.project } }],
      notify: "important",
    };
  });
}
