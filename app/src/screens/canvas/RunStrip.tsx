/** The run strip under the canvas toolbar (board CanvasNewDesign): where a design run is, step by step, in words; a glyph and a word per step, colour only repeats them. */
import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { ButtonLink } from "../../ds/Button";
import { Pill } from "../../ds/Pill";
import { TextAction } from "../../ds/Button";
import { withQuery, type RouteQuery } from "../../router";
import type { RunQuestionView } from "../../data/runs";
import { useRunDetail } from "../runs/run-data";
import { useTaskContext } from "../task-shared";
import { useCanvasStyles } from "./canvas-styles";
import { Glyph } from "./Glyph";
import { stripModel, type StripChip, type StripModel } from "./run-strip-model";
import { elapsed } from "./start-status-model";

/** 24 px outline paths: check, circle, alert circle, cross, dash and a dashed circle. */
const GLYPHS: Record<StripChip["glyph"], string> = {
  check: "M5 12.5l4.500 4.500L19 7.500",
  circle: "M3 12a9 9 0 1 0 18 0 9 9 0 0 0-18 0",
  alert: "M3 12a9 9 0 1 0 18 0 9 9 0 0 0-18 0M12 7.500v5.500M12 16.500v.5",
  cross: "M6 6l12 12M18 6L6 18",
  dash: "M6 12h12",
  dots: "M12 3v.5M17.500 4.500l-.3.4M21 10l-.5.1M21 14.500l-.5-.1M17.500 19.500l-.3-.4M12 21v-.5M6.500 19.500l.3-.4M3 14.500l.5-.1M3 10l.5.1M6.500 4.500l.3.4",
};

/** What the strip says changed: the step the run is at and its state, said once when it differs from before. */
const announcement = (name: string, model: StripModel): string => model.now ? `${name}: ${model.now.label} ${model.now.word}${model.now.detail ? ` ${model.now.detail}` : ""}. Run ${model.status.label.toLowerCase()}.` : "";

export function RunStrip({ runId, query, name, onModel, showOpenRun = true, hidden = false }: {
  runId: string; query: RouteQuery;
  /** A name for the run until the service answers with its title. */
  name?: string;
  /** Told each time the reading changes, so the page can show a failed branch's slot. */
  onModel?: (model: StripModel | null) => void;
  /** The run view is the run: its own strip has no link to it. */
  showOpenRun?: boolean;
  /** Read the run, tell onModel, show nothing: the canvas's status line speaks while the variants are drawn. */
  hidden?: boolean;
}) {
  useCanvasStyles();
  const { detail } = useRunDetail(runId);
  const tasks = useTaskContext().state.snapshot?.tasks;
  const waitOf = useMemo(() => (taskId: string) => ((tasks ?? []).find(t => t.id === taskId) as { queue?: { detail?: string } | null } | undefined)?.queue?.detail, [tasks]);
  const run = detail?.run as { title?: string; status?: string; reason?: string; pausedReason?: string } | null | undefined;
  const model = useMemo(() => run && detail ? stripModel({
    steps: detail.steps as never, definition: detail.definition as never, questions: detail.questions as RunQuestionView[],
    waitOf, children: detail.children as never, runStatus: String(run.status ?? "running"), ...(typeof run.reason === "string" ? { runReason: run.reason } : {}), paused: typeof run.pausedReason === "string" && run.pausedReason !== "",
    // Without the link to the run the strip is on the run's own page: its sentence says to act here.
    onRunPage: !showOpenRun,
  }) : null, [detail, run, waitOf, showOpenRun]);
  useEffect(() => { onModel?.(model); }, [model]);
  useEffect(() => () => onModel?.(null), []);
  const title = run?.title || name || "Design run";
  // The running step counts up once a second, so a step that sits still is visible as one.
  const since = model?.now?.since;
  const [clock, setClock] = useState(() => Date.now() / 1000);
  useEffect(() => {
    if (since === undefined) return;
    const timer = setInterval(() => setClock(Date.now() / 1000), 1000);
    return () => clearInterval(timer);
  }, [since]);
  // A live region: the first reading is the page's own state, later ones are news.
  const [said, setSaid] = useState("");
  const first = useRef(true), last = useRef("");
  useEffect(() => {
    if (!model) return;
    const words = announcement(title, model);
    if (first.current) { first.current = false; last.current = words; return; }
    if (words !== last.current) { last.current = words; setSaid(words); }
  }, [model, title]);
  const href = withQuery(`#/runs/${encodeURIComponent(runId)}`, query);
  if (hidden) return null;
  return <section className="cv-run" aria-label="Design run" data-run={runId}>
    <div className="cv-run__top">
      <span className="cv-label">Design run</span>
      {showOpenRun ? <TextAction href={href} className="cv-run__name">{title}</TextAction> : <strong className="cv-run__name">{title}</strong>}
      {/* The run view already says the run's state in its own words; a second pill there would say it twice. */}
      {model && showOpenRun && <Pill tone={model.status.tone}>{model.status.label}</Pill>}
      <span className="cv-grow" />
      {showOpenRun && <ButtonLink href={href} variant="quiet" size="sm" className="cv-run__open">Open run</ButtonLink>}
    </div>
    {!model && <p className="cv-cap" role="status">{detail?.error ? "The run could not be read. It continues; open the run to see it." : "Reading the run…"}</p>}
    {model && <>
      <ol className="cv-run__steps" aria-label="Run steps">
        {model.chips.map(c => <li key={c.id} className={`cv-step cv-step--${c.state} cv-step--tone-${c.tone}${c.now ? " is-now" : ""}`} data-step={c.id} data-state={c.state} aria-current={c.now ? "step" : undefined}>
          <Glyph d={GLYPHS[c.glyph]} /><strong>{c.label}</strong>
          <span className="cv-step__state">{c.word}{c.detail ? ` ${c.state === "answered" ? "" : "· "}${c.detail}` : ""}{c.now ? (c.since !== undefined ? ` · ${elapsed(clock - c.since)} so far` : " · now") : ""}</span>
        </li>)}
      </ol>
      <p className="cv-run__line" data-run-line="">{model.sentence}</p>
    </>}
    <p className="sr-only" role="status" aria-live="polite">{said}</p>
  </section>;
}
