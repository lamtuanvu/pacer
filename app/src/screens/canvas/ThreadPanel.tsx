/** The Comments tab: whether an agent listens, the threads by whose turn it is, and the open thread. */
import { useEffect, useRef, useState } from "preact/hooks";
import { Alert } from "../../ds/Alert";
import { AgentMark } from "../../ds/AgentMark";
import { Button } from "../../ds/Button";
import { CommentPin } from "../../ds/CommentPin";
import { Disclosure, TextArea } from "../../ds/Controls";
import { Kbd } from "../../ds/Kbd";
import { SegmentedControl, SelectableRow } from "../../ds/Patterns";
import { Pill } from "../../ds/Pill";
import { clock } from "../../../../src/view-model/time";
import type { BoardState } from "../../../../src/canvas/scan";
import { agentName, agentOf, agentStatus, boardFor, elementWords, GROUP_TITLES, groupThreads, matches, NO_GEOMETRY, placePins, textProblem, threadName, threadWord, type Numbered, type ThreadFilter } from "./comment-model";
import { isSubmit } from "./Composer";
import { SendBar } from "./SendBar";
import type { NumberedRevision } from "./SidePanel";
import { textKey, useKeptText, type Comments } from "./use-comments";

interface ThreadProps {
  comments: Comments; boards: BoardState[];
  /** The selected board and its revisions: opening a thread selects its board. */
  selected: BoardState | null; revisions: NumberedRevision[] | null;
  onCompare: (older: NumberedRevision, newer: NumberedRevision) => void;
}

function Addressed({ thread: t, boards, selected, revisions, onCompare }: ThreadProps & { thread: Numbered }) {
  const board = boardFor(t, boards);
  if (!t.addressedRevision || !board || !selected || board.id !== selected.id || board.view !== selected.view) return null;
  const at = revisions?.findLastIndex(r => r.hash === t.addressedRevision) ?? -1, revision = revisions?.[at], before = revisions?.[at - 1];
  if (!revision) return null;
  return <p className="cv-addressed"><span>Addressed in <strong>revision {revision.n}</strong></span>{before && <> · <Button variant="text" onClick={() => onCompare(before, revision)}><span className="cv-linkish">Compare with revision {before.n}</span></Button></>}</p>;
}

function OpenThread(props: ThreadProps & { thread: Numbered }) {
  const { comments: c, thread: t } = props;
  const [text, setText] = useKeptText(textKey(c.projectId, t.id));
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const ref = useRef<HTMLElement>(null);
  useEffect(() => { ref.current?.scrollIntoView?.({ block: "nearest" }); }, []);
  const run = async (work: ReturnType<Comments["store"]["replyTo"]>, done?: () => void) => {
    setBusy(true);
    setError(null);
    const result = await work;
    setBusy(false);
    if (result.ok) done?.(); else setError(result.message ?? "That did not work.");
  };
  const problem = textProblem(text), ready = !!text.trim() && !problem && !busy, shown = problem ?? error;
  const reply = () => { if (ready) void run(c.store.replyTo(t, text.trim()), () => setText("")); };
  const resolved = t.state === "resolved";
  return <article ref={ref} className="cv-thread" aria-label={`Comment ${t.n}`}>
    {c.changed(t) && <p className="cv-changed"><strong>Element changed.</strong> The element is gone, so the pin sits at its saved position.</p>}
    {t.comments.map(m => <div key={m.id} className="cv-message">
      <span className="cv-message__by">{m.author !== "human" && <AgentMark agent={agentOf(m.author, c.authorOf)} size={16} labelled={false} />}<strong>{agentName(m.author, c.authorOf)}</strong><span className="cv-cap">{clock(m.at, c.now / 1000)}</span></span>
      <p className="cv-message__text">{m.text}</p>
    </div>)}
    <Addressed {...props} />
    {shown && <p className="cv-error" role="alert">{shown}</p>}
    {!resolved && <TextArea aria-label="Reply" placeholder="Reply" rows={2} value={text} readOnly={busy} aria-invalid={!!shown} onInput={e => setText(e.currentTarget.value)} onKeyDown={e => { if (isSubmit(e)) reply(); }} />}
    <div className="cv-thread__actions">
      {c.person && <Button disabled={busy} onClick={() => void run(c.store.setThreadState(t, resolved ? "open" : "resolved"))}>{resolved ? "Reopen" : "Resolve"}</Button>}
      <span className="cv-grow" />
      {!resolved && <Button disabled={!ready} onClick={reply}>Reply</Button>}
    </div>
  </article>;
}

function ThreadRow(props: ThreadProps & { thread: Numbered }) {
  const { comments: c, thread: t, boards } = props, open = c.openId === t.id, word = threadWord(t), changed = c.changed(t);
  const board = boardFor(t, boards), title = board?.title || t.anchor.board;
  const g = board ? c.geometry[`${board.view}/${board.id}`] ?? NO_GEOMETRY : NO_GEOMETRY;
  const lost = !board || placePins([t], board, 1, g, null).unplaced.length > 0;
  const replies = t.comments.length - 1;
  const place = !board ? "its board is gone" : lost ? "not on the board" : changed ? "element changed" : replies ? `${replies} ${replies === 1 ? "reply" : "replies"}` : "";
  return <div className={`cv-thread-item${open ? " is-open" : ""}`}>
    <SelectableRow layout="list" selected={open} aria-pressed={undefined} aria-expanded={open} aria-label={threadName(t, changed)} onClick={() => c.openThread(open ? null : t.id)}>
      <CommentPin label={t.n} changed={changed} tone={t.state} />
      <span className="cv-row__text"><strong>{open ? title : t.comments[0]?.text}</strong><span className="cv-cap">{open ? (board && lost ? "not on the board" : elementWords(t.anchor)) : `${title}${place ? ` · ${place}` : ""}`}</span></span>
      <Pill tone={word.tone}>{word.label}</Pill>
    </SelectableRow>
    {open && <OpenThread key={t.id} {...props} />}
  </div>;
}

export function ThreadPanel(props: ThreadProps) {
  const { comments: c, selected } = props;
  const status = agentStatus(c.attachments, selected?.view ?? "base", c.now, c.authorOf);
  const shown = c.threads.filter(t => matches(t, c.filter));
  const open = groupThreads(shown).filter(x => x.id !== "resolved"), resolved = c.threads.filter(t => t.state === "resolved");
  const rows = (list: Numbered[]) => list.map(t => <ThreadRow key={t.id} {...props} thread={t} />);
  return <div className="cv-comments">
    <div className={`cv-agent cv-agent--${status.tone}`} role="status">
      <span className="cv-agent__dot" aria-hidden="true" />
      {status.agent && <AgentMark agent={status.agent} size={16} labelled={false} />}
      <span className="cv-row__text"><strong>{status.title}</strong><span className="cv-cap">{status.detail}</span></span>
    </div>
    <div className="cv-comments__list" data-threads="">
      {c.threadsError && <Alert tone="error" title="Comments could not be read" compact>{c.threadsError}</Alert>}
      {c.threads.length > 0 ? <>
        <SegmentedControl label="Show comments" value={c.filter} onChange={v => c.setFilter(v as ThreadFilter)} options={[{ value: "open", label: "Open" }, { value: "resolved", label: "Resolved" }, { value: "all", label: "All" }]} />
        {open.map(x => <section key={x.id} className="cv-list__group" aria-labelledby={`cv-group-${x.id}`}>
          <h3 id={`cv-group-${x.id}`} className="cv-label cv-list__heading">{GROUP_TITLES[x.id]} {x.threads.length}</h3>{rows(x.threads)}</section>)}
        {c.filter !== "resolved" && !open.length && <p className="cv-cap cv-comments__none">No open comments.</p>}
        {c.filter === "resolved" && !resolved.length && <p className="cv-cap cv-comments__none">No resolved comments.</p>}
        {resolved.length > 0 && (c.filter === "open"
          ? <Disclosure summary={<span className="cv-label">Resolved {resolved.length}</span>}>{rows(resolved)}</Disclosure>
          : <section className="cv-list__group" aria-labelledby="cv-group-resolved"><h3 id="cv-group-resolved" className="cv-label cv-list__heading">Resolved {resolved.length}</h3>{rows(resolved)}</section>)}
      </> : !c.threadsError && <div className="cv-comments__empty">
        <strong>No comments yet</strong>
        <p className="cv-cap">Turn on comment mode with <Kbd size="sm">C</Kbd>, then click an element on a board.</p>
        <p className="cv-cap">With the keyboard: <Kbd size="sm">Enter</Kbd> on a board's title, <Kbd size="sm">↓</Kbd> <Kbd size="sm">↑</Kbd> to an element, <Kbd size="sm">Enter</Kbd> to write. <Kbd size="sm">[</Kbd> <Kbd size="sm">]</Kbd> move between pins.</p>
      </div>}
    </div>
    <SendBar comments={c} />
  </div>;
}
