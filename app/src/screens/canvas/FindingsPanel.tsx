/** The Findings tab (board CanvasFindings): what the checks found about the selected board, the status control that findings hold back, and Regenerate. */
import { useEffect, useRef, useState } from "preact/hooks";
import { Button } from "../../ds/Button";
import { Pill } from "../../ds/Pill";
import { SegmentedControl, SelectableRow } from "../../ds/Patterns";
import { groupFindings, type Finding, type FindingRow } from "@pacer/view-model/canvas/finding-rows";
import type { BoardState } from "@pacer/view-model/wire/canvas";
import { BOARD_STATUSES } from "@pacer/protocol-schema/client/params/canvas";
import type { BoardStatus } from "@pacer/view-model/wire/canvas";
import { STATUS_WORDS } from "./BoardFrame";
import { Glyph } from "./Glyph";
import { blockingWords, countsOf, countsWords, findingLabel, isUnverified, SEVERITIES, SEVERITY_WORDS, STALE_RULE, where } from "./findings-model";

const LOCK = "M5 11h14v9H5zM8 11V8a4 4 0 0 1 8 0v3";
const EYE = "M2 12s4-7 10-7 10 7 10 7-4 7-10 7S2 12 2 12zM9 12a3 3 0 1 0 6 0 3 3 0 0 0-6 0";
const WARN = SEVERITY_WORDS.warn.glyph;

/**
 * The selected board's status control. While block findings are open Ready and Approved are held, in words; a person gets
 * "Override and mark ready" in their place, an agent is told only the person can. A failed write says "Not saved" right
 * under the control, which is where the person is looking, on a phone too.
 */
export function BoardStatusBlock({ board, blocking, unverified, human, busy, message, onStatus, onOverride, title = true, caption }: {
  board: BoardState; blocking: number; unverified: boolean;
  /** The caller is the person: only they may override. */
  human: boolean; busy: boolean;
  /** Why the last write was not saved. */
  message: string | null;
  onStatus: (status: BoardStatus) => void; onOverride: () => void;
  /** The board's name and status pill above the control. */
  title?: boolean;
  /** Said instead of the usual line about who may set which status, while nothing is held. */
  caption?: string;
}) {
  const held = blocking > 0;
  // A failed write says why next to the control; in a short panel (a phone) that spot may be scrolled out of sight.
  const notice = useRef<HTMLDivElement>(null);
  // Each write ends with busy going false, so a repeated failure with the same text scrolls again too.
  useEffect(() => { if (message && !busy) notice.current?.scrollIntoView?.({ block: "nearest" }); }, [message, busy]);
  const status = STATUS_WORDS[board.status] ?? STATUS_WORDS.draft;
  const options = BOARD_STATUSES.map(s => {
    const heldOption = held && s !== "draft";
    return { value: s, label: heldOption ? `${STATUS_WORDS[s].label} held` : STATUS_WORDS[s].label, disabled: heldOption,
      ...(heldOption ? { buttonProps: { title: `${STATUS_WORDS[s].label} is held while blocking findings are open` } } : {}) };
  });
  return <div className="cv-status" data-status-block="">
    {title && <div className="cv-status__head"><h2 className="cv-selected__title">{board.title || board.id}</h2><Pill tone={status.tone}>{status.label}</Pill></div>}
    <div className="cv-status__row">
      <span className="cv-label" id="cv-status-label">Status</span>
      <SegmentedControl checked label="Status" value={board.status} disabled={busy} onChange={value => onStatus(value as BoardStatus)} options={options} />
    </div>
    {message && <div ref={notice} className="cv-notice cv-notice--warn" role="alert"><Glyph d={WARN} /><span className="cv-notice__text"><strong>Not saved</strong><span>{message}</span></span></div>}
    {held && human && <>
      <Button className="cv-override" disabled={busy} onClick={onOverride}><Glyph d={LOCK} />Override and mark ready</Button>
      <span className="cv-cap">{unverified && blocking === 1 ? "Nothing could render this board, so nothing was checked." : `${blockingWords(blocking)}.`} Your override is recorded for this content only. Agents cannot override; they fix the findings.</span>
    </>}
    {held && !human && <div className="cv-notice cv-notice--info" role="status"><Glyph d={SEVERITY_WORDS.info.glyph} />
      <span className="cv-notice__text"><span>Ready is held: {blocking} blocking {blocking === 1 ? "finding is" : "findings are"} open. Fix them and set Ready again. Only the person can override.</span></span></div>}
    {!held && <span className="cv-cap">{caption ?? "Agents can set Draft and Ready. Only you can approve."}</span>}
  </div>;
}

/** One finding. With an element it is a toggle button that highlights the element; without one it is a plain row. */
function Row({ finding, picked, onPick }: { finding: FindingRow; picked: boolean; onPick: (() => void) | null }) {
  const words = SEVERITY_WORDS[finding.severity];
  const body = <span className="cv-finding__text">
    <span className="cv-finding__top">
      <Pill tone={words.tone}><Glyph d={words.glyph} />{words.label}</Pill>
      <span className="cv-mono">{finding.rule}</span>
      {where(finding) && <span className="cv-cap">{where(finding)}</span>}
      {finding.overridden && <span className="cv-on"><Glyph d={LOCK} />Overridden</span>}
      {picked && <span className="cv-on"><Glyph d={EYE} />Highlighted on the board</span>}
    </span>
    <span className="cv-finding__message">{finding.message}</span>
    {finding.selector && <code className="cv-mono cv-finding__selector">{finding.selector}</code>}
  </span>;
  return onPick
    ? <SelectableRow className="cv-finding" selected={picked} aria-label={findingLabel(finding, picked)} onClick={onPick}
      onKeyDown={e => { if (e.key === "Escape" && picked) onPick(); }}>{body}</SelectableRow>
    : <div className="cv-finding cv-finding--plain">{body}</div>;
}

export interface FindingsPanelProps {
  board: BoardState;
  /** The findings made for this board's current content. */
  findings: Finding[];
  error: string | null;
  /** Outlines an element of a board's frame through the bridge; null clears it. */
  onHighlight: (boardKey: string, selector: string | null) => void;
  boardKey: string;
  human: boolean; busy: boolean; message: string | null;
  onStatus: (status: BoardStatus) => void; onOverride: () => void;
  /** Extracts the design system again from its source (system-init with force); throws with the reason. */
  onRegenerate: (plugin: string) => Promise<void>;
  /** Said to screen readers, politely. */
  say: (words: string) => void;
}

export function FindingsPanel(p: FindingsPanelProps) {
  const [picked, setPicked] = useState<string | null>(null);
  const [regenerating, setRegenerating] = useState(false);
  const [regenError, setRegenError] = useState<string | null>(null);
  const highlight = useRef(p.onHighlight);
  highlight.current = p.onHighlight;
  // Another board: nothing stays highlighted.
  useEffect(() => { setPicked(null); setRegenError(null); }, [p.boardKey]);
  const rows = groupFindings(p.findings);
  const pickedFinding = picked === null ? undefined : rows.find(f => f.id === picked);
  const selector = pickedFinding?.selector ?? null;
  useEffect(() => {
    if (!selector) return;
    highlight.current(p.boardKey, selector);
    return () => highlight.current(p.boardKey, null);
  }, [selector, p.boardKey]);
  useEffect(() => { if (picked !== null && !pickedFinding) setPicked(null); }, [pickedFinding, picked]);

  const counts = countsOf(p.findings), unverified = isUnverified(p.findings), total = rows.length;
  const title = p.board.title || p.board.id;
  const anySelector = rows.some(f => f.selector);
  const regenerate = async (plugin: string) => {
    setRegenerating(true); setRegenError(null);
    try { await p.onRegenerate(plugin); p.say("Design system regenerated. Check the board again to clear this finding."); }
    catch (e) { setRegenError(e instanceof Error ? e.message : String(e)); }
    finally { setRegenerating(false); }
  };
  const pick = (f: FindingRow) => () => setPicked(was => was === f.id ? null : f.id);
  return <div className="cv-findings">
    <div className="cv-fsum" role="status">
      {unverified
        ? <><strong>Not verified</strong><span className="cv-cap">No page could render this board, so no check ran.</span></>
        : total
          ? <><strong>{total} {total === 1 ? "finding" : "findings"} on {title}</strong><span className="cv-cap">{countsWords(counts)}.{anySelector ? " Select one to see its element on the board." : ""}</span></>
          : <><strong>No findings on {title}</strong><span className="cv-cap">The checks found nothing to fix.</span></>}
    </div>
    {p.error && <p className="cv-error" role="alert">{p.error}</p>}
    {unverified && <div className="cv-notice cv-notice--warn cv-notice--wide" role="status"><Glyph d={WARN} />
      <span className="cv-notice__text"><strong>Not verified: no renderer</strong><span>Open the canvas in the app or a browser tab so a page can render the board, then check again.</span></span></div>}
    {SEVERITIES.filter(s => counts[s]).map(s => <section key={s} className="cv-fgroup" aria-label={SEVERITY_WORDS[s].label}>
      <div className="cv-fgroup__head"><Glyph d={SEVERITY_WORDS[s].glyph} /><span className="cv-label">{SEVERITY_WORDS[s].label}</span><span className="cv-cap">{counts[s]}</span></div>
      {rows.filter(f => f.severity === s).map(f => <div key={f.id} className="cv-fitem">
        <Row finding={f} picked={picked === f.id} onPick={f.selector ? pick(f) : null} />
        {f.rule === STALE_RULE && <div className="cv-fact" role={regenError ? "alert" : undefined}>
          <span>This finding is about the design system, not the board.</span>
          {regenError && <span><strong>Not regenerated.</strong> {regenError}</span>}
          <Button className="cv-regen" busy={regenerating} onClick={() => void regenerate(f.plugin)}>{regenerating ? "Regenerating…" : "Regenerate"}</Button>
          <span className="cv-cap">Runs system-init with force and extracts the system again from its source. The current system is replaced.</span>
        </div>}
      </div>)}
    </section>)}
    <BoardStatusBlock board={p.board} blocking={counts.open} unverified={unverified} human={p.human} busy={p.busy} message={p.message} onStatus={p.onStatus} onOverride={p.onOverride} />
  </div>;
}
