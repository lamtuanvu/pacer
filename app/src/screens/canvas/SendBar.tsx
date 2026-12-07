/** The bottom of the Comments tab: sends the drafts, says what has not been picked up, and the project's send mode. */
import { useState } from "preact/hooks";
import { Button } from "../../ds/Button";
import { Switch } from "../../ds/Controls";
import { ago } from "../../../../src/view-model/time";
import { commentCount } from "./comment-model";
import type { CommentResult } from "../../data/canvas";
import type { Comments } from "./use-comments";

export function SendBar({ comments: c }: { comments: Comments }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [said, setSaid] = useState("");
  const { drafts, startViews, queued } = c.plan;
  const immediate = c.sendMode === "immediate";
  const run = async (work: () => Promise<CommentResult>, done: string) => {
    setBusy(true);
    setError(null);
    const result = await work();
    setBusy(false);
    if (result.ok) setSaid(done); else { setSaid(""); setError(result.message ?? "That did not work."); }
  };
  const send = () => run(async () => {
    if (!startViews) return c.store.sendComments();
    let result: CommentResult = { ok: true };
    for (const view of startViews) { result = await c.store.sendComments({ view, newAgent: true }); if (!result.ok) break; }
    return result;
  }, `${commentCount(drafts)} sent`);
  return <section className="cv-send" aria-label="Send comments">
    {queued.map(q => <div key={q.view} className="cv-queued" role="status">
      <span><strong>Queued, not picked up.</strong> {commentCount(q.threads.length)} sent {ago(q.since, c.now / 1000)}. {c.reasonFor(q.view)}</span>
      <div><Button disabled={busy} onClick={() => void run(() => c.store.sendComments({ view: q.view, threads: q.threads.map(t => t.id), newAgent: true }), `${commentCount(q.threads.length)} sent to a new task`)}>Send to a new task instead</Button></div>
    </div>)}
    <span className="cv-cap">{drafts ? `${drafts} ${drafts === 1 ? "draft" : "drafts"}, not sent yet` : "Nothing to send. Pins you add start as drafts."}</span>
    {error && <p className="cv-error" role="alert">{error}</p>}
    <Button variant="primary" busy={busy} disabled={!drafts} onClick={() => void send()}>{!drafts ? "Send comments" : startViews ? "Send to an agent" : `Send ${commentCount(drafts)}`}</Button>
    <div className="cv-send__mode">
      <span className="cv-row__text"><strong id="cv-send-mode">Send as I write</strong><span className="cv-cap">This project · each comment is sent when you save it</span></span>
      <Switch size="sm" aria-labelledby="cv-send-mode" checked={immediate} disabled={busy} onChange={() => void run(() => c.store.setSendMode(immediate ? "batch" : "immediate"), "")} />
      <strong aria-hidden="true">{immediate ? "On" : "Off"}</strong>
    </div>
    <p className="sr-only" role="status">{said}</p>
  </section>;
}
