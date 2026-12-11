/** The Build tab (board CanvasVerify): build from an approved board, the handoff, and what the built screen differs in. */
import { useEffect, useRef, useState } from "preact/hooks";
import { Button, ButtonLink } from "../../ds/Button";
import { Pill } from "../../ds/Pill";
import { SelectableRow } from "../../ds/Patterns";
import type { BoardState } from "../../../../src/canvas/scan";
import type { BoardStatus } from "../../../../src/canvas/schema";
import { STATUS_WORDS } from "./BoardFrame";
import { BoardStatusBlock } from "./FindingsPanel";
import { Glyph } from "./Glyph";
import { SEVERITY_WORDS } from "./findings-model";
import type { Attempt, Compared } from "../../data/canvas";
import { attemptWords, buildView, byWords, clock, diffLabel, diffRows, diffWord, differences, foundCount, fromDesignRun, fromWords, size, type Diff } from "./verify-model";

const WARN = SEVERITY_WORDS.warn.glyph;
const EYE = "M2 12s4-7 10-7 10 7 10 7-4 7-10 7S2 12 2 12zM9 12a3 3 0 1 0 6 0 3 3 0 0 0-6 0";
const PLAY = "M8 5l11 7-11 7z";
/** A circle with a cross (board CanvasVerify: the failed-attempt notice), and two sheets for Copy. */
const FAILED = "M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18zM9 9l6 6M15 9l-6 6";
const COPY = "M9 9h11v11H9zM5 15V4h11";
/** What a refused verify says when the board changed after its handoff (the plugin's own words). */
export const STALE_REFUSAL = "conflict: Handoff is out of date; run handoff again";

/** Run statuses of a build that is still going. */
const LIVE_RUN = new Set(["started", "running", "waiting"]);
const RUN_WORDS: Record<string, { label: string; tone: "info" | "good" | "bad" | "neutral" }> = {
  started: { label: "Started", tone: "info" }, running: { label: "Running", tone: "info" }, waiting: { label: "Running", tone: "info" },
  done: { label: "Done", tone: "good" }, failed: { label: "Failed", tone: "bad" }, stopped: { label: "Stopped", tone: "neutral" },
};

export type ComparedState = { state: "loading" } | { state: "error"; message: string } | { state: "ready"; data: Compared | null; attempt?: Attempt | null };

export interface VerifyPanelProps {
  board: BoardState; boardKey: string; projectId: string;
  compared: ComparedState;
  /** A canvas kind is on, names a handoff tool, and this service can build. */
  canBuild: boolean;
  /** The caller is the person: only they start a build. */
  human: boolean; busy: boolean;
  workflow: string;
  /** The board's build run and where to open it: how it stands (a run status, or "started" just now) and the content it builds. */
  started: { run: string; href: string; status: string; hash?: string; workflow?: string } | null;
  /** Hands the board off and starts the run; throws with the reason. */
  onBuild: () => Promise<void>;
  picked: string | null; onPick: (key: string | null) => void;
  onHighlight: (boardKey: string, selector: string | null) => void;
  /** The command that verifies this board against a running screen, for the person to copy. */
  verifyCommand: string;
  blocking: number; unverified: boolean; message: string | null;
  onStatus: (status: BoardStatus) => void; onOverride: () => void;
  say: (words: string) => void;
  /** On a phone the Build tab is a full-height sheet: the result and any failed notice first, the actions in a sticky footer. */
  sheet?: boolean;
}

function DiffRow({ d, picked, onPick }: { d: Diff; picked: boolean; onPick: () => void }) {
  return <SelectableRow className="cv-finding cv-diff" selected={picked} aria-label={diffLabel(d, picked)} onClick={onPick} onKeyDown={e => { if (e.key === "Escape" && picked) { e.preventDefault(); onPick(); } }}>
    <span className="cv-finding__text">
      <span className="cv-finding__top">
        <Pill tone="warn"><Glyph d={WARN} />{diffWord(d)}</Pill>
        <span className="cv-mono">{d.property}</span>
        {picked && <span className="cv-on"><Glyph d={EYE} />Highlighted on the board</span>}
      </span>
      {/* The element by name (`button "Sign up"`); its selector stays below, for whoever builds it. */}
      {d.name !== d.selector && <span className="cv-strong cv-diff__name">{d.name}</span>}
      <span className="cv-diff__pair"><span className="cv-label">Expected</span><code className="cv-mono cv-strong">{d.expected}</code></span>
      <span className="cv-diff__pair"><span className="cv-label">Actual</span><code className="cv-mono cv-strong">{d.actual}</code></span>
      <code className="cv-mono cv-finding__selector">{d.selector}</code>
    </span>
  </SelectableRow>;
}

/** An address in words such as http://[::1]:<port>/ or http://127.0.0.1:5173/. */
const ADDRESS = /(https?:\/\/\S+?)(?=[.,;]?(?:\s|$))/g;
/** Text with each address in it as one code span that never breaks inside (UI-11): a line breaks only between addresses. */
function addressed(text: string) {
  return text.split(ADDRESS).map((part, i) => i % 2 ? <code key={i} className="cv-mono cv-nowrap">{part}</code> : part);
}

/** A verify that failed before it made a result (board: Verify refused, Verify timed out): what happened, to which address, and the reason code. */
function AttemptNotice({ attempt, copy, copied }: { attempt: Attempt; copy: () => void; copied: string }) {
  const w = attemptWords(attempt);
  return <><div className="cv-notice cv-notice--bad cv-notice--wide cv-notice--attempt" role="alert"><Glyph d={FAILED} /><span className="cv-notice__text"><strong>{w.title}</strong>
    <span>{addressed(w.body)}</span>
    <Facts bare rows={[[attempt.code === "timeout" ? "Address" : "Address given", attempt.url], ["Reason", attempt.code], ...(attempt.from ? [["Tried by", byWords(attempt.from)] as [string, string]] : [])]} />
    {w.next && <span>{w.next}</span>}</span></div>
    <div className="cv-attempt__copy"><Button className="cv-attempt__btn" onClick={copy}><Glyph d={COPY} />Copy verify command</Button><span className="sr-only" role="status" aria-live="polite">{copied}</span></div></>;
}

function Facts({ rows, bare }: { rows: [string, string][]; bare?: boolean }) {
  return <dl className={bare ? "cv-facts cv-facts--bare" : "cv-facts"}>{rows.map(([k, v]) => <div key={k} className="cv-facts__row"><dt className="cv-label">{k}</dt><dd className={/^https?:\/\//.test(v) ? "cv-mono cv-address" : "cv-mono"} title={/^https?:\/\//.test(v) ? v : undefined}>{v}</dd></div>)}</dl>;
}

export function VerifyPanel(p: VerifyPanelProps) {
  const { board } = p;
  const title = board.title || board.id;
  const view = buildView(board);
  const [building, setBuilding] = useState(false), [failed, setFailed] = useState<string | null>(null);
  const [copied, setCopied] = useState("");
  const highlight = useRef(p.onHighlight);
  highlight.current = p.onHighlight;
  useEffect(() => { setFailed(null); setCopied(""); }, [p.boardKey]);
  const data = p.compared.state === "ready" ? p.compared.data : null;
  const attempt = p.compared.state === "ready" ? p.compared.attempt ?? null : null;
  const rows = data ? diffRows(data.result) : [];
  const pickedRow = p.picked === null ? undefined : rows.find(r => r.key === p.picked);
  const selector = view.kind === "compared" ? pickedRow?.selector ?? null : null;
  useEffect(() => {
    if (!selector) return;
    highlight.current(p.boardKey, selector);
    return () => highlight.current(p.boardKey, null);
  }, [selector, p.boardKey]);
  useEffect(() => { if (p.picked !== null && !pickedRow) p.onPick(null); });

  const handoff = board.handoff;
  // Build this is gone once the build starts: focus moves to what took its place, the Handed off line.
  const handed = useRef<HTMLDivElement>(null);
  const [focusHanded, setFocusHanded] = useState(false);
  useEffect(() => { if (focusHanded && handed.current) { handed.current.focus(); setFocusHanded(false); } });
  const build = async () => {
    setBuilding(true); setFailed(null);
    try { await p.onBuild(); setFocusHanded(true); p.say(`Handed off ${title} and started a build run.`); }
    catch (e) { setFailed(e instanceof Error ? e.message : String(e)); }
    finally { setBuilding(false); }
  };
  const copy = async () => {
    try { await navigator.clipboard.writeText(p.verifyCommand); setCopied("Command copied"); } catch { setCopied("Copy failed; select the command and copy it"); }
  };
  // A build run still going for this content is shown instead of a second Build this.
  const live = !!p.started && LIVE_RUN.has(p.started.status) && (p.started.hash === undefined || p.started.hash === board.hash);
  const offer = board.status === "approved" && (!board.incoming || fromDesignRun(board.view)) && !board.problem && p.human && p.canBuild && (view.kind === "none" || view.kind === "stale") && !live;
  const again = view.kind === "stale";
  const command = `pacer canvas build ${p.projectId} ${board.id}`;
  const runState = p.started ? RUN_WORDS[p.started.status] ?? { label: p.started.status, tone: "neutral" as const } : null;
  const runLine = p.started && runState && <div className="cv-buildrun"><span className="cv-label">Build run</span><code className="cv-mono">{p.started.workflow ?? p.workflow}</code><Pill tone={runState.tone}>{live && <Glyph d={PLAY} />}{runState.label}</Pill><ButtonLink href={p.started.href} size="sm">Open run</ButtonLink></div>;

  let body;
  if (p.compared.state === "error") body = <p className="cv-error" role="alert">{p.compared.message}</p>;
  else if (view.kind === "none") {
    const why = view.why === "approved"
      ? p.human ? "This board is approved. A person can build it." : "This board is approved. Only a person can build from it."
      : view.why === "incoming" ? "An incoming board is built once it reaches the base view."
        : view.why === "problem" ? "This board's file cannot be read, so there is nothing to build from."
          : `This board is ${STATUS_WORDS[view.why].label.toLowerCase()}. A person builds from it once they approve it.`;
    body = <div className="cv-verify__main">
      {live
        ? <div ref={handed} tabIndex={-1} className="cv-fsum"><strong>Handed off</strong><span className="cv-cap">The board went to its build run. What it builds shows here when it finishes.</span></div>
        : <div className="cv-fsum"><strong>Not built yet</strong><span className="cv-cap">{why}</span></div>}
      {runLine}
      {view.why === "approved" && !p.canBuild && <div className="cv-notice cv-notice--info cv-notice--wide" role="status"><Glyph d={SEVERITY_WORDS.info.glyph} /><span className="cv-notice__text"><span>Building from a board needs a design plugin that is turned on and offers a handoff.</span></span></div>}
      {view.why === "approved" && p.canBuild && p.human && !live && <ol className="cv-steps">
        {[["Hands the board off", <>Writes the build brief and the acceptance points, <code className="cv-mono">handoff/{board.id}.md</code> and <code className="cv-mono">handoff/{board.id}.accept.json</code>, on the build run's own branch. Your checkout is not changed. The design goes as it is, committed or not.</>],
          ["Starts a build run", <>Workflow <code className="cv-mono">{p.workflow}</code>, in the repository that holds this project. Its brief names both files.</>],
          ["The run checks its work", <>Before it says done, it runs verify against the screen it built. The result shows on this tab.</>]].map(([head, text], i) =>
          <li key={i} className="cv-effect"><span className="cv-effect__n" aria-hidden="true">{i + 1}</span><span className="cv-effect__body"><strong>{head}</strong><span className="cv-cap">{text}</span></span></li>)}
      </ol>}
    </div>;
  } else if (view.kind === "handed") body = <div className="cv-verify__main">
    <div ref={handed} tabIndex={-1} className="cv-fsum"><strong>Handed off</strong><span className="cv-cap">{handoff ? `${clock(handoff.at)} · ${handoff.points} acceptance ${handoff.points === 1 ? "point" : "points"} · ${size(handoff.viewport)}, ${handoff.theme}${handoff.from ? ` · in ${fromWords(handoff.from).replace(/^T/, "t")}'s build run` : ""}` : ""}</span></div>
    {runLine}
    {attempt ? <>
      <div className="cv-fsum"><strong>Not verified yet</strong><span className="cv-cap">{attemptWords(attempt).lead}</span></div>
      <AttemptNotice attempt={attempt} copy={() => void copy()} copied={copied} />
    </> : <>
    <div className="cv-notice cv-notice--wide" role="status"><Glyph d={SEVERITY_WORDS.info.glyph} /><span className="cv-notice__text"><strong>Not verified yet</strong>
      <span>Nothing has loaded the built screen, so there is nothing to compare. The building agent runs verify once the screen is running. You can run it too:</span>
      <code className="cv-mono cv-cmd">{p.verifyCommand}</code><span className="cv-cap">Only addresses on this machine are loaded.</span>
      <span><Button size="sm" onClick={() => void copy()}>Copy verify command</Button></span></span></div>
    <p className="sr-only" role="status" aria-live="polite">{copied}</p></>}
  </div>;
  else if (view.kind === "stale") body = <div className="cv-verify__main">
    <div className="cv-fsum"><strong>Handoff out of date</strong><span className="cv-cap">{handoff ? `Handed off ${clock(handoff.at)}. The board changed after that.` : ""}</span></div>
    <div className="cv-notice cv-notice--warn cv-notice--wide" role="status"><Glyph d={WARN} /><span className="cv-notice__text"><strong>Handoff out of date</strong>
      <span>The board changed after it was handed off, so its acceptance points no longer describe it. Verify is refused until the board is handed off again.</span>
      <code className="cv-mono cv-cmd">{STALE_REFUSAL}</code></span></div>
    {data && <div className="cv-last"><span className="cv-label">Last result</span><span>{differences(data.result.mismatches.length)} at {clock(data.result.at)}, against the old handoff. It is kept as a record and is not shown against the changed board.</span></div>}
    {runLine}
  </div>;
  else {
    const n = data ? foundCount(data.result) : rows.length, omitted = data?.result.omitted ?? 0;
    const facts: [string, string][] = data ? [
      ["Built", data.result.url],
      ["Checked", `${clock(data.result.at)}${data.shots ? ` · ${size(data.shots.viewport)}, ${data.shots.theme}` : ""}`],
      ...(data.result.from ? [["Checked by", byWords(data.result.from)] as [string, string]] : []),
      ...(handoff ? [["Handed off", clock(handoff.at)] as [string, string]] : []),
      ...(handoff?.from ? [["Handoff", `In ${fromWords(handoff.from).replace(/^T/, "t")}'s build run`] as [string, string]] : []),
    ] : [];
    body = <div className="cv-verify__main">
      <div className="cv-fsum" role="status">
        <strong>{n ? `${differences(n)} on ${title}` : `No differences on ${title}`}</strong>
        <span className="cv-cap">{handoff ? `${handoff.points} acceptance ${handoff.points === 1 ? "point" : "points"} ${n ? "were compared" : "all match"}. ` : ""}{data ? `${data.result.extraElements} other ${data.result.extraElements === 1 ? "element" : "elements"} on the built screen were not compared. ` : ""}Lengths match within 1 px.</span>
      </div>
      {p.compared.state === "loading" && !data && <p className="cv-cap cv-pad">Loading the result…</p>}
      {attempt && (!data || attempt.at > data.result.at) && <AttemptNotice attempt={attempt} copy={() => void copy()} copied={copied} />}
      {data && <Facts rows={facts} />}
      {runLine}
      {n > 0 && <section className="cv-fgroup" aria-label="Differences">
        <div className="cv-fgroup__head"><Glyph d={WARN} /><span className="cv-label">Differences</span><span className="cv-cap">{n}</span></div>
        {rows.map(d => <DiffRow key={d.key} d={d} picked={p.picked === d.key} onPick={() => p.onPick(p.picked === d.key ? null : d.key)} />)}
        {omitted > 0 && <p className="cv-cap cv-pad">{rows.length} are listed; {omitted} more were found and are not listed.</p>}
      </section>}
    </div>;
  }
  const caption = view.kind === "handed" || view.kind === "compared" ? "Handed off. Build this comes back if the board changes. The board's status is not changed by a handoff." : undefined;
  const lapsed = again && !offer && board.status !== "approved";
  if (p.sheet) {
    const canVerify = (view.kind === "handed" || view.kind === "compared") && !!p.verifyCommand;
    const hint = copied || (canVerify ? "Verify again after starting the dev server." : again ? "Verify is refused until the board is handed off again." : "");
    return <div className="cv-verify cv-verify--sheet">
      <div className="cv-verify__scroll">
        {body}
        {failed && <div className="cv-notice cv-notice--bad" role="alert"><Glyph d={WARN} /><span className="cv-notice__text"><strong>The build did not start</strong><span>{failed}</span></span></div>}
        {lapsed && <span className="cv-cap cv-pad" role="status">{p.human ? "The board changed, so its approval lapsed. Approve the changed board to hand it off again." : "The board changed, so its approval lapsed. Only a person can approve it and hand it off again."}</span>}
      </div>
      {(canVerify || offer) && <div className="cv-verify__foot cv-verify__foot--sheet">
        {hint && <span className="cv-cap" role="status" aria-live="polite">{hint}</span>}
        <div className="cv-verify__btns">
          {offer && <Button className="cv-build" variant={canVerify ? "secondary" : "primary"} busy={building} onClick={() => void build()}>{building ? "Starting…" : again ? "Build this again" : "Build this"}</Button>}
          {canVerify && <Button variant="primary" onClick={() => void copy()}>Copy verify command</Button>}
        </div>
      </div>}
    </div>;
  }
  return <div className="cv-verify">
    {body}
    <div className="cv-verify__foot cv-status-foot">
      <BoardStatusBlock board={board} blocking={p.blocking} unverified={p.unverified} human={p.human} busy={p.busy} message={p.message} onStatus={p.onStatus} onOverride={p.onOverride} {...(caption ? { caption } : {})} />
      {failed && <div className="cv-notice cv-notice--bad" role="alert"><Glyph d={WARN} /><span className="cv-notice__text"><strong>The build did not start</strong><span>{failed}</span></span></div>}
      {lapsed && <span className="cv-cap" role="status">{p.human ? "The board changed, so its approval lapsed. Approve the changed board to hand it off again." : "The board changed, so its approval lapsed. Only a person can approve it and hand it off again."}</span>}
      {offer && <>
        <Button className="cv-build" variant="primary" busy={building} onClick={() => void build()}><Glyph d={PLAY} />{building ? "Starting…" : again ? "Build this again" : "Build this"}</Button>
        <span className="cv-cap">{again ? "Hands the changed board off again and starts a new run." : `Hands this board off and starts a run with the workflow ${p.workflow}.`} The same as <code className="cv-mono">{command}</code>.</span>
      </>}
    </div>
  </div>;
}
