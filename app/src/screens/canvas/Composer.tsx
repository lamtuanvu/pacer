/** Writing a comment: a popover at the picked point, or a bottom sheet on a narrow screen. */
import { useEffect, useRef, useState } from "preact/hooks";
import { Button } from "../../ds/Button";
import { TextArea } from "../../ds/Controls";
import { Dialog } from "../../ds/Dialog";
import { Kbd } from "../../ds/Kbd";
import { composerPosition, elementWords, textProblem } from "./comment-model";
import { textKey, useKeptText, type Comments } from "./use-comments";

const COMMAND = typeof navigator !== "undefined" && /Mac|iPhone|iPad/.test(navigator.platform) ? "⌘" : "Ctrl";
export const isSubmit = (e: KeyboardEvent): boolean => e.key === "Enter" && (e.metaKey || e.ctrlKey) && !e.isComposing;

export function Composer({ comments: c, stage, narrow }: { comments: Comments; stage: { width: number; height: number }; narrow: boolean }) {
  const [text, setText] = useKeptText(textKey(c.projectId));
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const input = useRef<HTMLTextAreaElement>(null);
  const picked = c.composing!;
  useEffect(() => { input.current?.focus({ preventScroll: true }); setError(null); }, [picked]);
  const problem = textProblem(text), ready = !!text.trim() && !problem && !busy;
  const submit = async () => {
    if (!ready) return;
    setBusy(true);
    const failed = await c.save(text);
    // Saved: the composer is gone.
    if (failed) { setError(failed); setBusy(false); input.current?.focus({ preventScroll: true }); }
  };
  const immediate = c.sendMode === "immediate", shown = problem ?? error;
  const where = `${c.composedBoard?.title || picked.anchor.board} · ${picked.hit ? elementWords(picked.hit) : picked.whole ? "Whole board" : "at this point"}`;
  // The text is kept for the next comment; while it is being saved the composer stays.
  const leave = () => { if (!busy) c.closeComposer(false); };
  const form = <div className="cv-compose">
    {!narrow && <strong>New comment</strong>}
    <span className="cv-compose__where">{where}</span>
    <TextArea ref={input} data-autofocus="" aria-label="Comment" rows={3} value={text} readOnly={busy} aria-invalid={!!shown} onInput={e => setText(e.currentTarget.value)} />
    {shown && <p className="cv-error" role="alert">{shown}</p>}
    <div className="cv-compose__actions">
      <Button variant="primary" busy={busy} disabled={!ready} onClick={() => void submit()}>{immediate ? "Save and send" : "Save draft"}</Button>
      <Button variant="quiet" disabled={busy} onClick={() => c.closeComposer(true)}>Cancel</Button>
      {!narrow && <span className="cv-cap cv-compose__keys"><Kbd size="sm">{COMMAND}</Kbd> <Kbd size="sm">↵</Kbd> saves</span>}
    </div>
    <span className="cv-cap">{immediate ? "It is sent when you save it." : "It stays a draft until you send it."}</span>
  </div>;
  if (narrow) return <Dialog title="New comment" sheet close={leave}><div data-composer="" onKeyDown={e => { if (isSubmit(e)) void submit(); }}>{form}</div></Dialog>;
  const at = composerPosition(c.composePoint ?? { x: 0, y: 0 }, stage);
  // Inside the canvas, whose keys pan and whose wheel and drags move it: none of those are meant while writing.
  return <div className="cv-composer" data-composer="" role="dialog" aria-label="New comment" style={{ transform: `translate(${at.x}px, ${at.y}px)` }}
    onKeyDown={e => {
      e.stopPropagation();
      if (isSubmit(e)) void submit(); else if (e.key === "Escape" && !e.isComposing) leave();
    }} onWheel={e => e.stopPropagation()} onClick={e => e.stopPropagation()}>{form}</div>;
}
