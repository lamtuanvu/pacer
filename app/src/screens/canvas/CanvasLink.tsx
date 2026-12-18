/** The run view's way back to the canvas (board CanvasNewDesign): a Canvas row above the steps, on once the project exists, and off with its reason in words otherwise. */
import { useEffect, useState } from "preact/hooks";
import { Button, ButtonLink } from "../../ds/Button";
import { hrefFor, routes, type RouteQuery } from "../../router";
import { useCanvasStyles } from "./canvas-styles";
import type { CanvasClient, ProjectSummary } from "../../data/canvas";

/** The folder a run started from the canvas names on the first line of its brief (`Project folder: design/<slug>/`). */
export const folderOfBrief = (brief: unknown): string | null => typeof brief === "string" ? /^Project folder: (\S+\/)$/.exec(brief.split("\n")[0]!)?.[1] ?? null : null;
/** The canvas project the run's `system` step made (its result names it), or null before that step has finished. */
export function projectOfSteps(steps: readonly { stepId: string; attempt: number; result?: unknown }[]): string | null {
  const row = steps.filter(s => s.stepId === "system" && typeof (s.result as { project?: unknown } | undefined)?.project === "string").sort((a, b) => b.attempt - a.attempt)[0];
  return row ? (row.result as { project: string }).project : null;
}

export function CanvasLink({ run, steps, api, canList, query, revision }: {
  run: { brief?: unknown } | null; steps: readonly { stepId: string; attempt: number; result?: unknown }[];
  api: CanvasClient; canList: boolean; query: RouteQuery;
  /** Changes when the run does, so the open projects are read again. */
  revision?: unknown;
}) {
  useCanvasStyles();
  const folder = folderOfBrief(run?.brief), project = projectOfSteps(steps);
  const [open, setOpen] = useState<boolean | null>(null);
  useEffect(() => {
    if (!project || !canList) { setOpen(null); return; }
    let active = true;
    api.call<{ projects: ProjectSummary[] }>("canvas.project.list", {}).then(
      r => { if (active) setOpen((r.projects ?? []).some(p => p.id === project)); },
      () => { if (active) setOpen(null); });
    return () => { active = false; };
  }, [api, project, canList, revision]);
  if (!folder && !project) return null;
  const where = folder ? <code className="cv-mono">{folder}</code> : null;
  const reason = !project ? "The canvas opens once the Design system step has made the project."
    : open === false ? "This canvas is not open. The project folder is closed or gone." : null;
  return <section className="rv-section" aria-label="Canvas" data-canvas-link="">
    <h2 className="rv-title">Canvas</h2>
    <div className="cv-link-row">
      {project && open !== false
        ? <ButtonLink variant="primary" size="sm" className="cv-link-row__button" href={hrefFor(routes.canvas(project), query)}>Open canvas</ButtonLink>
        : <Button size="sm" className="cv-link-row__button" disabled>Open canvas</Button>}
      {where}
      {reason && <span className="rv-cap" role="status">{reason}</span>}
    </div>
  </section>;
}
