/** The status line of a design run that is drawing (board CanvasStart, frame 3): who is at work, for how long, what comes next, and Stop. */
import { useEffect, useMemo, useState } from "preact/hooks";
import { Button } from "../../ds/Button";
import { Pill } from "../../ds/Pill";
import { useRunDetail } from "../runs/run-data";
import { elapsed, startStatus, type StartStatus, type StartStatusInput } from "./start-status-model";

/** Reads the run and tells the page its placeholders; shows the line while the variants are being drawn. */
export function StartStatusLine({ runId, executorOf, hasBoard, boardsByBranch, onModel, stop }: {
  runId: string;
  executorOf: StartStatusInput["executorOf"];
  hasBoard: StartStatusInput["hasBoard"];
  boardsByBranch?: StartStatusInput["boardsByBranch"];
  onModel: (model: StartStatus | null) => void;
  /** Stops the run at its current revision; resolves when the service answered. */
  stop: (runId: string, rev: number) => Promise<void>;
}) {
  const { detail } = useRunDetail(runId);
  const run = detail?.run as { status?: string; createdAt?: number; rev?: number } | null | undefined;
  const model = useMemo(() => run && detail ? startStatus({
    runStatus: String(run.status ?? "running"), createdAt: Number(run.createdAt ?? 0), steps: detail.steps as never, definition: detail.definition as never,
    executorOf, hasBoard, boardsByBranch,
  }) : null, [detail, run, executorOf, hasBoard, boardsByBranch]);
  useEffect(() => { onModel(model); }, [model]);
  useEffect(() => () => onModel(null), []);
  // The clock: once a second while the line shows.
  const [now, setNow] = useState(() => Date.now() / 1000);
  useEffect(() => {
    if (!model) return;
    const timer = setInterval(() => setNow(Date.now() / 1000), 1000);
    return () => clearInterval(timer);
  }, [!!model]);
  const [confirming, setConfirming] = useState(false), [stopping, setStopping] = useState(false), [failed, setFailed] = useState<string | null>(null);
  // Said once per change of who works or what comes next; the ticking clock is never announced.
  const words = model ? `${model.headline}. ${model.next}` : "";
  const [said, setSaid] = useState("");
  useEffect(() => { if (words) setSaid(words); }, [words]);
  if (!model) return null;
  const doStop = async () => {
    if (typeof run?.rev !== "number") return;
    setStopping(true); setFailed(null);
    try { await stop(runId, run.rev); setConfirming(false); }
    catch (e) { setFailed(e instanceof Error ? e.message : String(e)); }
    finally { setStopping(false); }
  };
  return <section className="cv-start" aria-label="Design run status" data-start-status={runId}>
    <p className="cv-start__line">
      <span className="cv-start__dot" aria-hidden="true" />
      <span className="cv-start__who"><strong>{model.headline}</strong>{model.executors.map(e => <Pill key={e} tone="neutral">{e}</Pill>)}</span>
      <span className="cv-start__sep" aria-hidden="true" />
      <span className="cv-start__time"><span className="sr-only">Elapsed: </span>{elapsed(now - model.since)} elapsed</span>
      <span className="cv-start__sep" aria-hidden="true" />
      <span className="cv-start__next">{model.next}</span>
    </p>
    <span className="cv-grow" />
    {model.stoppable && !confirming && <Button size="sm" onClick={() => setConfirming(true)}>Stop</Button>}
    {confirming && <span className="cv-start__confirm" role="group" aria-label="Stop the run">
      <span className="cv-cap">Stop every agent of this run? Work they finished stays in Runs.</span>
      <Button size="sm" onClick={() => setConfirming(false)} disabled={stopping}>Keep drawing</Button>
      <Button size="sm" variant="danger" busy={stopping} onClick={() => void doStop()}>Stop the run</Button>
    </span>}
    {failed && <span className="cv-error" role="alert">The run could not be stopped: {failed}</span>}
    <p className="sr-only" role="status" aria-live="polite">{said}</p>
  </section>;
}
