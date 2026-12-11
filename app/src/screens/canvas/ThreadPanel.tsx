/** The Comments tab: whether an agent listens, the threads by whose turn it is, and the open thread. */
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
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
import { agentName, agentOf, agentStatus, boardFor, elementWords, GROUP_TITLES, groupThreads, matches, NO_GEOMETRY, placePins, textProblem, threadName, threadWord, type GroupId, type Numbered, type ThreadFilter } from "./comment-model";
import { isSubmit } from "./Composer";
import { SendBar } from "./SendBar";
import type { NumberedRevision } from "./SidePanel";
import type { CommentResult } from "../../data/canvas";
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
  const busy = c.busy.has(t.id), alive = useRef(true);
  const ref = useRef<HTMLElement>(null), input = useRef<HTMLTextAreaElement>(null), state = useRef<HTMLButtonElement>(null);
  useEffect(() => { ref.current?.scrollIntoView?.({ block: "nearest" }); return () => { alive.current = false; }; }, []);
  /** Where focus belongs once a write is done: its button was disabled meanwhile. */
  const [focus, setFocus] = useState<{ on: "reply" | "state" } | null>(null);
  useEffect(() => { 
    // Not if the person went on elsewhere meanwhile.
    const at = document.activeElement;
    if (focus && (!at || at === document.body || !ref.current?.contains || ref.current.contains(at))) (focus.on === "state" ? state : input).current?.focus({ preventScroll: true }); }, [focus]);
  const run = async (on: "reply" | "state", work: () => ReturnType<Comments["store"]["replyTo"]>, done: (r: CommentResult) => void) => {
    const result = await c.once(t.id, async () => { setError(null); return work(); });
    if (!result) return;
    if (result.ok) done(result); else if (alive.current) setError(result.message ?? "That did not work."); else c.say(result.message ?? "That did not work.");
    setFocus({ on });
  };
  const problem = textProblem(text), ready = !!text.trim() && !problem && !busy, shown = problem ?? error;
  const reply = () => {
    if (ready) void run("reply", () => c.store.replyTo(t, text.trim()), r => { setText(""); c.say(!r.thread || r.thread.delivery === "draft" ? "Reply saved as a draft" : r.thread.delivery === "queued" ? "Reply queued" : "Reply sent"); });
  };
  const resolved = t.state === "resolved";
  const settle = () => void run("state", () => c.store.setThreadState(t, resolved ? "open" : "resolved"), () => c.say(`Comment ${t.n} ${resolved ? "reopened" : "resolved"}`));
  return <article ref={ref} className="cv-thread" aria-label={`Comment ${t.n}`}>
    {c.changed(t) && <p className="cv-changed"><strong>Element changed.</strong> The element is gone, so the pin sits at its saved position.</p>}
    {c.retexted(t) && <p className="cv-retexted">{t.addressedRevision || t.state !== "open" ? <><strong>Changed as requested.</strong> The pin stays on the element.</> : <><strong>Its text changed.</strong> The pin stays on the element.</>}</p>}
    {t.comments.map(m => <div key={m.id} className="cv-message">
      <span className="cv-message__by">{m.author !== "human" && <AgentMark agent={agentOf(m.author, c.authorOf)} size={16} labelled={false} />}<strong>{agentName(m.author, c.authorOf)}</strong><span className="cv-cap">{clock(m.at, c.now / 1000)}</span></span>
      <p className="cv-message__text">{m.text}</p>
    </div>)}
    <Addressed {...props} />
    {shown && <p className="cv-error" role="alert">{shown}</p>}
    {!resolved && <TextArea ref={input} aria-label="Reply" placeholder="Reply" rows={2} value={text} readOnly={busy} aria-invalid={!!shown} onInput={e => setText(e.currentTarget.value)} onKeyDown={e => { if (isSubmit(e)) reply(); }} />}
    <div className="cv-thread__actions">
      {!c.refused.has(t.id) && <Button ref={state} disabled={busy} onClick={settle}>{resolved ? "Reopen" : "Resolve"}</Button>}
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
  const status = agentStatus(c.attachments, selected?.view ?? "base", c.now, c.authorOf, c.stepOver);
  const held = c.openId && c.heldGroup ? { id: c.openId, group: c.heldGroup } : undefined;
  const shown = c.threads.filter(t => matches(t, c.filter) || t.id === c.openId);
  const groups = groupThreads(shown, held).filter(x => x.id !== "resolved" || c.filter !== "open" || x.threads.some(t => t.id === c.openId));
  const resolved = c.threads.filter(t => t.state === "resolved");
  const rows = (list: Numbered[]) => list.map(t => <ThreadRow key={t.id} {...props} thread={t} />);
  const heading = (id: GroupId, n: number) => <h3 key={`group-${id}`} className="cv-label cv-list__heading">{GROUP_TITLES[id]} {n}</h3>;
  // Drawing the list again may move a row: what had focus in it keeps it.
  const list = useRef<HTMLDivElement>(null), focused = document.activeElement as HTMLElement | null;
  useLayoutEffect(() => { if (focused?.isConnected && list.current?.contains?.(focused) && document.activeElement !== focused && (document.activeElement ?? document.body) === document.body) focused.focus({ preventScroll: true }); });
  return <div className="cv-comments">
    <div className={`cv-agent cv-agent--${status.tone}`} role="status">
      <span className="cv-agent__dot" aria-hidden="true" />
      {status.agent && <AgentMark agent={status.agent} size={16} labelled={false} />}
      <span className="cv-row__text"><strong>{status.title}</strong><span className="cv-cap">{status.detail}</span></span>
    </div>
    <div className="cv-comments__list" data-threads="" ref={list}>
      {c.threadsError && <Alert tone="error" title="Comments could not be read" compact>{c.threadsError}</Alert>}
      {c.threads.length > 0 ? <>
        <SegmentedControl label="Show comments" value={c.filter} onChange={v => { const next = v as ThreadFilter, t = c.threads.find(x => x.id === c.openId); c.setFilter(next); if (t && !matches(t, next)) c.openThread(null); }} options={[{ value: "open", label: "Open" }, { value: "resolved", label: "Resolved" }, { value: "all", label: "All" }]} />
        {groups.map(x => x.threads).flat().length === 0 && <p className="cv-cap cv-comments__none">{c.filter === "resolved" ? "No resolved comments." : "No open comments."}</p>}
        {/* One list: a thread that changes group keeps its box, and what is being written in it. */}
        <div className="cv-list__group">{groups.flatMap(x => [heading(x.id, x.threads.length), ...rows(x.threads)])}</div>
        {c.filter === "open" && resolved.some(t => t.id !== c.openId) && <Disclosure summary={<span className="cv-label">Resolved {resolved.filter(t => t.id !== c.openId).length}</span>}>{rows(resolved.filter(t => t.id !== c.openId))}</Disclosure>}
      </> : !c.threadsError && <div className="cv-comments__empty">
        <strong>No comments yet</strong>
        <p className="cv-cap">Turn on comment mode with <Kbd size="sm">C</Kbd>, then click an element on a board.</p>
        <p className="cv-cap">With the keyboard: <Kbd size="sm">Enter</Kbd> on a board's title, <Kbd size="sm">↓</Kbd> <Kbd size="sm">↑</Kbd> to an element, <Kbd size="sm">Enter</Kbd> to write. <Kbd size="sm">[</Kbd> <Kbd size="sm">]</Kbd> move between pins.</p>
      </div>}
    </div>
    <SendBar comments={c} />
  </div>;
}
