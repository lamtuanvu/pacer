// Sent comments that have not reached an agent. Derived from the stored batches, so one project view
// has at most one item however long it waits. The Rust twin is `canvas_delivery_items` in
// crates/read-model/src/attention.rs; the query and the words must match it.
import type { AttentionItem } from "../attention/types";
import { taskDatabase } from "../tasks/store";
import type { Ctx } from "../types";

export const DELIVERY_ATTENTION_S = 300;

const SQL = `SELECT b.project_id AS project, b.view AS view, p.name AS name, MIN(b.at) AS at, COUNT(DISTINCT t.id) AS n, MAX(b.target) AS holder
  FROM canvas_batches b JOIN canvas_projects p ON p.id = b.project_id
  JOIN canvas_threads t ON t.batch_id = b.id AND t.delivery = 'queued' AND t.state <> 'resolved'
  WHERE b.state = 'queued' AND ? - b.at >= ${DELIVERY_ATTENTION_S}
  GROUP BY b.project_id, b.view ORDER BY b.project_id, b.view`;

export function deriveCanvasAttention(ctx: Ctx): AttentionItem[] {
  const db = taskDatabase(ctx);
  // A read never creates the canvas tables.
  if (!db.query("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'canvas_batches'").get()) return [];
  return db.query<{ project: string; view: string; name: string; at: number; n: number; holder: string | null }, [number]>(SQL).all(ctx.now).map(r => {
    const what = `${r.n} comment${r.n === 1 ? "" : "s"} on “${r.name}”${r.view === "base" ? "" : ` (${r.view})`}`;
    return {
      id: `canvas_delivery:${r.project}/${r.view}`, kind: "canvas_delivery", severity: "problem", repo: null,
      title: r.holder ? "Design comments are not picked up yet" : "Design comments are not delivered",
      detail: r.holder ? `The agent has not picked up ${what} yet. pacer keeps trying.` : `${what} did not reach an agent. pacer keeps trying.`,
      raisedAt: r.at, since: r.at,
      actions: [{ label: "Open canvas", op: "ui.open", params: { view: "canvas", id: r.project } }],
      notify: "important",
    };
  });
}
