/** The canvas panel: the board list with the selected board's status, and the selected board's revisions. */
import type { ComponentChildren, Ref } from "preact";
import { useEffect, useState } from "preact/hooks";
import { AgentMark } from "../../ds/AgentMark";
import { Button } from "../../ds/Button";
import { Checkbox } from "../../ds/Controls";
import { groupFindings, type Finding } from "../../../../src/canvas/finding-rows";
import type { SystemView } from "../../data/canvas";
import { PanelTabs } from "../../ds/PanelTabs";
import { SelectableRow } from "../../ds/Patterns";
import { Pill } from "../../ds/Pill";
import { ago } from "../../../../src/view-model/time";
import type { BoardState } from "../../../../src/canvas/scan";
import type { BoardStatus } from "../../../../src/canvas/schema";
import type { RevisionRow } from "../../../../src/canvas/store";
import { authorLabel, isIncomingChange, originWords, PROBLEM_WORDS, STATUS_WORDS } from "./BoardFrame";
import { BoardStatusBlock, FindingsPanel } from "./FindingsPanel";
import { countsOf, isUnverified } from "./findings-model";
import { SystemPanel } from "./SystemPanel";
import { VerifyPanel, type VerifyPanelProps } from "./VerifyPanel";
import { sectionTitle } from "./canvas-layout";
import { ThreadPanel } from "./ThreadPanel";
import type { Comments } from "./use-comments";
import { boardKeyOf } from "./CanvasStage";

export type CanvasPanelTab = "boards" | "findings" | "system" | "revisions" | "build" | "comments";
/** A revision with its 1-based number (oldest first) for display. */
export type NumberedRevision = RevisionRow & { n: number };

/** "file" edits, restores and agent authors in words. */
export function revisionAuthor(author: string): string {
  if (author === "file") return "File edit";
  if (author === "restore") return "Restored";
  return authorLabel(author);
}
const short = (hash: string) => hash.slice(0, 7);
const nowSeconds = () => Date.now() / 1000;

function BoardRow({ board, selected, onSelect }: { board: BoardState; selected: boolean; onSelect: () => void }) {
  const status = STATUS_WORDS[board.status] ?? STATUS_WORDS.draft;
  const problem = board.problem ? PROBLEM_WORDS[board.problem] : null;
  const title = board.title || board.id;
  const row = <SelectableRow layout="list" selected={selected} onClick={onSelect} title={title}>
    {board.incoming && <AgentMark agent={board.author ?? "task"} size={16} labelled={false} />}
    <span className="cv-row__text"><strong>{title}</strong>
      {isIncomingChange(board)
        ? <span className="cv-cap"><strong className="cv-strong">Incoming</strong> · {originWords(board)}</span>
        : board.incoming ? <span className="cv-cap">{originWords(board)}</span>
        : <code className="cv-mono cv-muted">{board.file}</code>}
    </span>
    {problem ? <Pill tone={problem.tone}>{problem.short}</Pill> : <Pill tone={status.tone}>{status.label}</Pill>}
  </SelectableRow>;
  // Incoming rows sit indented under the base board they change.
  return board.incoming ? <div className="cv-row-indent">{row}</div> : row;
}

/** A branch of the run that failed and wrote no board: a row that says so, with no board to select. */
export interface FailedRow { branch: string; agent?: string;
  /** A variant the person did not choose: a neutral row named by its board (board CanvasNewDesign frame 04), never a failure. */
  notChosen?: { title: string } }

function BoardList({ boards, sections, selected, onSelect, failed = [] }: { boards: BoardState[]; sections: Map<string, string>; selected: string | null; onSelect: (key: string) => void; failed?: FailedRow[] }) {
  // Sections in index order, unsectioned boards last; each base board is followed by its incoming boards.
  const base = boards.filter(b => !b.incoming);
  const incomingFor = (b: BoardState) => boards.filter(o => o.incoming && (o.id === b.id || o.variantOf === b.id));
  const orphans = boards.filter(o => o.incoming && !base.some(b => b.id === o.id || o.variantOf === b.id));
  const groups: { id: string | null; boards: BoardState[] }[] = [];
  for (const b of base) {
    const id = b.section ?? null, group = groups.find(g => g.id === id) ?? (groups.push({ id, boards: [] }), groups.at(-1)!);
    group.boards.push(b, ...incomingFor(b));
  }
  if (orphans.length) groups.push({ id: "", boards: orphans });
  const failedRows = failed.map(f => f.notChosen ? <div key={`none-${f.branch}`} className="cv-row-indent" data-not-chosen-row={f.branch}><div className="cv-failed-row cv-failed-row--none">
    <span className="cv-row__text"><strong>{f.notChosen.title}</strong><span className="cv-cap">{f.agent ? `${f.agent} · ` : ""}not chosen, not used</span></span><Pill tone="neutral">Not chosen</Pill></div></div>
    : <div key={`failed-${f.branch}`} className="cv-row-indent" data-failed-row={f.branch}><div className="cv-failed-row">
    <span className="cv-row__text"><strong>Branch {f.branch}</strong><span className="cv-cap">{f.agent ? `${f.agent} · ` : ""}branch {f.branch} failed, no board</span></span><Pill tone="bad">Failed</Pill></div></div>);
  // A plain list of toggle buttons (one per board), grouped by section: Tab moves between them.
  return <div role="group" aria-label="Boards" className="cv-list">
    {groups.map(g => <div key={g.id ?? "-"} role="group" aria-label={g.id ? sectionTitle(sections, g.id) : g.id === "" ? "Incoming boards" : "Other boards"} className="cv-list__group">
      {(g.id || groups.length > 1) && <div className="cv-label cv-list__heading" aria-hidden="true">{g.id ? sectionTitle(sections, g.id) : g.id === "" ? "Incoming" : "Other"}</div>}
      {g.boards.map(b => <BoardRow key={boardKeyOf(b)} board={b} selected={selected === boardKeyOf(b)} onSelect={() => onSelect(boardKeyOf(b))} />)}
    </div>)}
    {failedRows}
  </div>;
}

/** "Last change 4 min ago by Codex": a file edit or restore says so instead of an author. */
export function lastChangeWords(r: Pick<RevisionRow, "author" | "at">, now = nowSeconds()): string {
  const when = ago(r.at / 1000, now);
  if (r.author === "file") return `Last change ${when}, edited in the file`;
  if (r.author === "restore") return `Last change ${when}, restored from an earlier revision`;
  return `Last change ${when} by ${authorLabel(r.author)}`;
}

/** What the Findings and status controls need about the selected board. */
export interface StatusProps {
  human: boolean; message: string | null; onOverride: () => void;
  /** A Claude Design export opened read-only: no status can be written. */
  readOnly?: boolean;
}

function SelectedBoard({ board, revisions, findings, onStatus, onShowRevisions, busy, status: st }: {
  board: BoardState; revisions: NumberedRevision[] | null; findings: Finding[]; onStatus: (status: BoardStatus) => void; onShowRevisions: () => void; busy: boolean; status: StatusProps;
}) {
  const revisionCount = revisions?.length ?? null, latest = revisions?.at(-1);
  return <section className="cv-selected" aria-labelledby="cv-selected-title">
    <div className="cv-selected__facts">
      <h2 id="cv-selected-title" className="cv-selected__title">{board.title || board.id}</h2>
      {board.status_note && <span className="cv-cap" data-status-note="">Shown as {STATUS_WORDS[board.status]?.label ?? board.status}: {board.status_note}.</span>}
      <code className="cv-mono cv-muted">{board.file}{board.viewport ? ` · ${board.viewport}` : ""}{revisionCount !== null ? ` · ${revisionCount} ${revisionCount === 1 ? "revision" : "revisions"}` : ""}</code>
      {latest && <span className="cv-cap">{lastChangeWords(latest)}</span>}
      {isIncomingChange(board) && <span className="cv-cap">Incoming from {originWords(board)}. It reaches the base view when {board.view.startsWith("task:") ? "its task's" : "that checkout's"} changes are merged.</span>}
      {board.incoming && !isIncomingChange(board) && <span className="cv-cap">{originWords(board).replace(/^from/, "From")}{board.status === "approved" ? ". Build it from the Build tab." : "."}</span>}
    </div>
    {!board.incoming && st.readOnly && <span className="cv-cap" data-read-only="">Read-only: import a copy to change its status.</span>}
    {!board.incoming && !st.readOnly && <BoardStatusBlock board={board} title={false} blocking={countsOf(findings).open} unverified={isUnverified(findings)} human={st.human} busy={busy}
      message={st.message} onStatus={onStatus} onOverride={st.onOverride} />}
    <div><Button size="sm" onClick={onShowRevisions}>Show revisions</Button></div>
  </section>;
}

/** A restore records the restored content again: it names the earlier revision with the same content. */
export function restoredFrom(r: NumberedRevision, all: NumberedRevision[]): number | null {
  if (r.author !== "restore") return null;
  // The latest earlier revision with that content, whatever order `all` is in.
  const earlier = all.filter(o => o.n < r.n && o.hash === r.hash).map(o => o.n);
  return earlier.length ? Math.max(...earlier) : null;
}

function Revisions({ board, revisions, error, onCompare, onRestore, busy, compareRef, readOnly = false }: {
  /** A read-only export: its revisions can be compared, never restored. */
  readOnly?: boolean;
  board: BoardState; revisions: NumberedRevision[] | null; error: string | null; compareRef?: Ref<HTMLButtonElement>;
  onCompare: (older: NumberedRevision, newer: NumberedRevision) => void; onRestore: (revision: NumberedRevision) => void; busy: boolean;
}) {
  const [chosen, setChosen] = useState<string[]>([]);
  useEffect(() => { setChosen([]); }, [board.view, board.id]);
  const list = [...(revisions ?? [])].reverse();
  const current = list[0];
  const toggle = (hashAt: string) => setChosen(c => c.includes(hashAt) ? c.filter(x => x !== hashAt) : [...c, hashAt].slice(-2));
  const keyOf = (r: NumberedRevision) => `${r.n}:${r.hash}`;
  const pair = chosen.map(k => list.find(r => keyOf(r) === k)).filter((r): r is NumberedRevision => !!r).sort((a, b) => a.n - b.n);
  return <div className="cv-revisions">
    <div className="cv-revisions__head"><strong>{board.title || board.id}</strong><span className="cv-cap">{revisions ? `${revisions.length} ${revisions.length === 1 ? "revision" : "revisions"}` : ""}</span></div>
    {error && <p className="cv-error" role="alert">{error}</p>}
    {!revisions && !error && <p className="cv-cap">Loading revisions…</p>}
    {revisions && !revisions.length && <p className="cv-cap">No revisions are recorded for this board yet.</p>}
    {!!list.length && <fieldset className="cv-revisions__list">
      <legend className="sr-only">Choose two revisions to compare</legend>
      {list.map(r => <div key={keyOf(r)} className={`cv-revision${chosen.includes(keyOf(r)) ? " is-chosen" : ""}`}>
        <label className="cv-revision__pick">
          <Checkbox checked={chosen.includes(keyOf(r))} onChange={() => toggle(keyOf(r))} aria-label={`Revision ${r.n}${r === current ? ", current" : ""}, compare`} />
          <span className="cv-row__text">
            <span><strong>Revision {r.n}</strong>{r === current ? " · current" : ""} · <code className="cv-mono cv-muted">{short(r.hash)}</code></span>
            <span className="cv-cap">{restoredFrom(r, list) !== null ? `Restored from revision ${restoredFrom(r, list)}` : revisionAuthor(r.author)} · {ago(r.at / 1000, nowSeconds())}</span>
          </span>
        </label>
        {r !== current && !board.incoming && !readOnly && <Button size="sm" variant="quiet" disabled={busy} aria-label={`Restore revision ${r.n}`} onClick={() => onRestore(r)}>Restore</Button>}
      </div>)}
    </fieldset>}
    <div className="cv-revisions__actions">
      <Button ref={compareRef} size="sm" disabled={pair.length !== 2} onClick={() => pair.length === 2 && onCompare(pair[0]!, pair[1]!)}>Compare selected</Button>
      <span className="cv-cap">{pair.length === 2 ? `Revision ${pair[0]!.n} and ${pair[1]!.n}` : "Choose two revisions."}</span>
    </div>
    <span className="cv-cap">Restoring writes the old content as a new revision; nothing is lost.</span>
  </div>;
}

/**
 * The panel's tabs. The strip's order is the board's: Boards, Findings, System, Build, Revisions, Comments. When the panel is narrower than the
 * tabs, the selected tab stays, then Boards, Findings, Build, Comments, System, then Revisions (`keep`): a finished design run's boards are built
 * from the Build tab, so it is never the one in "+N" (board CanvasNewDesign frame 05).
 */
export function canvasPanelTabs(p: { boards: number; design: boolean; build: boolean; comments: number | null; findings: number }) {
  return [{ id: "boards", label: "Boards", keep: 0, badge: p.boards, badgeLabel: ["board", "boards"] as const },
    ...(p.design ? [{ id: "findings", label: "Findings", keep: 1, badge: p.findings, badgeLabel: ["finding", "findings"] as const }, { id: "system", label: "System", keep: 4 }] : []),
    ...(p.design && p.build ? [{ id: "build", label: "Build", keep: 2 }] : []),
    { id: "revisions", label: "Revisions", keep: 5 },
    ...(p.comments !== null ? [{ id: "comments", label: "Comments", keep: 3, badge: p.comments, badgeLabel: ["open comment", "open comments"] as const }] : [])];
}

export function CanvasSidePanel({ boards, sections, selected, onSelect, tab, onTab, revisions, revisionsError, onStatus, onCompare, onRestore, busy, compareRef, comments, design, failed, findings, findingsError, status, onHighlight, onRegenerate, say, system, checksNote, build }: {
  comments: Comments; boards: BoardState[]; sections: Map<string, string>; selected: BoardState | null; onSelect: (key: string) => void;
  tab: CanvasPanelTab; onTab: (tab: CanvasPanelTab) => void;
  revisions: NumberedRevision[] | null; revisionsError: string | null;
  onStatus: (status: BoardStatus) => void;
  onCompare: (older: NumberedRevision, newer: NumberedRevision) => void;
  onRestore: (revision: NumberedRevision) => void;
  busy: boolean;
  /** The "Compare selected" button, so closing a compare can return focus to it. */
  compareRef?: Ref<HTMLButtonElement>;
  /** A check kind is on and covers this project: the Findings and System tabs show. */
  design: boolean;
  /** Branches of this project's run that failed and wrote no board. */
  failed?: FailedRow[];
  /** A kind is on but this project names none it serves: the panel says checks do not apply. */
  /** Why no checks show: the project names no kind a check plugin serves, or its canvas.json cannot be read so its kind is unknown. */
  checksNote?: "kind" | "unreadable";
  /** The findings made for the selected board's current content. */
  findings: Finding[];
  findingsError: string | null;
  status: StatusProps;
  onHighlight: (boardKey: string, selector: string | null) => void;
  onRegenerate: (plugin: string) => Promise<void>;
  say: (words: string) => void;
  /** The Build tab: the handoff and the comparison of the selected board. Absent when no design plugin is on. */
  build?: Omit<VerifyPanelProps, "board" | "boardKey" | "projectId" | "busy" | "human" | "blocking" | "unverified" | "message" | "onStatus" | "onOverride" | "onHighlight" | "say"> & { projectId: string };
  system: { projectId: string; rev: number; read: () => Promise<SystemView | null>; create: () => Promise<void>; previewBase: string; origin: string };
}) {
  const key = selected ? boardKeyOf(selected) : null;
  const tabs = canvasPanelTabs({ boards: boards.length, design, build: !!build, comments: comments.enabled ? comments.threads.filter(t => t.state !== "resolved").length : null, findings: groupFindings(findings).length });
  const panel = (id: CanvasPanelTab, body: ComponentChildren) => <div id={`cv-panel-${id}-panel`} role="tabpanel" aria-labelledby={`cv-panel-${id}-tab`} className="cv-panel__body">{body}</div>;
  return <div className="cv-panel">
    <PanelTabs id="cv-panel" label="Canvas panel" compact value={tab} onChange={t => onTab(t as CanvasPanelTab)} tabs={tabs} maxVisible={design && build ? 5 : 4} />
    {tab === "boards"
      ? panel("boards", <>
        <BoardList boards={boards} sections={sections} selected={key} onSelect={onSelect} failed={failed} />
        {checksNote && <p className="cv-cap cv-pad" data-checks-note="">{checksNote === "unreadable" ? "Checks can't run: this project's canvas.json can't be read, so its kind is unknown. They return once the file is valid." : "Checks don't apply to this project. Its canvas.json names no kind that a check plugin serves."}</p>}
        {selected && <SelectedBoard board={selected} revisions={revisions} findings={findings} onStatus={onStatus} onShowRevisions={() => onTab("revisions")} busy={busy} status={status} />}
      </>)
      : tab === "findings" && design ? panel("findings", selected && key
        ? <FindingsPanel board={selected} boardKey={key} findings={findings} error={findingsError} onHighlight={onHighlight} human={status.human} busy={busy} message={status.message}
          onStatus={onStatus} onOverride={status.onOverride} onRegenerate={onRegenerate} say={say} />
        : <p className="cv-cap cv-pad">Select a board to see what the checks found.</p>)
      : tab === "system" && design ? panel("system", <SystemPanel {...system} say={say} />)
      : tab === "build" && design && build ? panel("build", selected && key
        ? <VerifyPanel {...build} board={selected} boardKey={key} busy={busy} human={status.human} blocking={countsOf(findings).open} unverified={isUnverified(findings)} message={status.message}
          onStatus={onStatus} onOverride={status.onOverride} onHighlight={onHighlight} say={say} />
        : <p className="cv-cap cv-pad">Select a board to see its handoff and what was built.</p>)
      : tab === "comments" ? panel("comments", <ThreadPanel comments={comments} boards={boards} selected={selected} revisions={revisions} onCompare={onCompare} />)
      : panel("revisions", selected ? <Revisions board={selected} revisions={revisions} error={revisionsError} onCompare={onCompare} onRestore={onRestore} busy={busy} compareRef={compareRef} readOnly={!!status.readOnly} />
        : <p className="cv-cap">Select a board to see its revisions.</p>)}
  </div>;
}
