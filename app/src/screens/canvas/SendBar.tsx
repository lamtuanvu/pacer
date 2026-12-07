/** The bottom of the Comments tab: sends the drafts, says what has not been picked up, and the project's send mode. */
import { useEffect, useRef, useState } from "preact/hooks";
import { Button } from "../../ds/Button";
import { Switch } from "../../ds/Controls";
import { ago } from "../../../../src/view-model/time";
import { commentCount } from "./comment-model";
import type { CommentResult } from "../../data/canvas";
import type { Comments } from "./use-comments";

export function SendBar({ comments: c }: { comments: Comments }) {
  /** An object, so that the same words again count as a new error. */
  const [error, setError] = useState<{ text: string } | null>(null);
  const alert = useRef<HTMLParagraphElement>(null);
  // It may come up below the fold, or at 375 behind the bottom bar (canvas.css leaves room for that). Focus stays where it is.
  useEffect(() => { if (error) alert.current?.scrollIntoView?.({ block: "nearest" }); }, [error]);
  const [said, setSaid] = useState("");
  const project = c.projectId, busy = c.busy.has(`send/${project}`);
  const { drafts, draftThreads, startViews, queued } = c.plan;
  const immediate = c.sendMode === "immediate";
  const run = async (work: () => Promise<CommentResult>, done: string) => {
    setError(null);
    const result = await c.once(`send/${project}`, work);
    if (!result) return;
    if (result.ok) setSaid(done); else { setSaid(""); setError({ text: result.message ?? "That did not work." }); }
  };
  // The project is the one shown when the button was pressed, for every view.
  const send = () => run(async () => {
    // Exactly the drafts the label counts, not ones made meanwhile in another tab.
    const ids = (view?: string) => draftThreads.filter(t => view === undefined || t.anchor.view === view).map(t => t.id);
    if (!startViews) return c.store.sendComments({ project, threads: ids() });
    let result: CommentResult = { ok: true };
    for (const view of startViews) { result = await c.store.sendComments({ project, view, threads: ids(view), newAgent: true }); if (!result.ok) break; }
    return result;
  }, `${commentCount(drafts)} sent`);
  return <section className="cv-send" aria-label="Send comments">
    {queued.map(q => c.starting(q.view, q.since) ? <p key={q.view} className="cv-cap" role="status">Sent. The agent is starting.</p> : <div key={q.view} className="cv-queued" role="status">
      <span><strong>Queued, not picked up.</strong> {commentCount(q.threads.length)} sent {ago(q.since, c.now / 1000)}. {c.reasonFor(q.view)}</span>
      <div><Button onClick={() => void run(() => c.store.sendComments({ project, view: q.view, threads: q.threads.map(t => t.id), newAgent: true }), `${commentCount(q.threads.length)} sent to a new task`)}>Send to a new task instead</Button></div>
    </div>)}
    <span className="cv-cap">{drafts ? `${drafts} ${drafts === 1 ? "draft" : "drafts"}, not sent yet` : "Nothing to send. Pins you add start as drafts."}</span>
    {error && <p ref={alert} className="cv-error" role="alert">{error.text}</p>}
    <Button variant="primary" busy={busy} disabled={!drafts} onClick={() => void send()}>{!drafts ? "Send comments" : startViews ? "Send to an agent" : `Send ${commentCount(drafts)}`}</Button>
    <div className="cv-send__mode">
      <span className="cv-row__text"><strong><label id="cv-send-mode" htmlFor="cv-send-switch">Send as I write</label></strong><span className="cv-cap">This project · each comment is sent when you save it</span></span>
      <Switch id="cv-send-switch" size="sm" aria-labelledby="cv-send-mode" checked={immediate} disabled={busy} onChange={() => void run(() => c.store.setSendMode(immediate ? "batch" : "immediate"), "")} />
      <strong aria-hidden="true">{immediate ? "On" : "Off"}</strong>
    </div>
    <p className="sr-only" role="status">{said}</p>
  </section>;
}
