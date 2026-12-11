/** One board on the canvas: title, status and origin in words, and its live preview in a sandboxed frame. */
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { AgentMark } from "../../ds/AgentMark";
import { Button } from "../../ds/Button";
import { LOOPBACK_ORIGIN } from "../../data/store";
import { headerParts, headerRoom } from "./canvas-layout";
import { Pill } from "../../ds/Pill";
import type { JSX } from "preact";
import { CommentLayer } from "./CommentLayer";
import type { LaidOutBoard } from "./CanvasStage";
import type { Comments } from "./use-comments";
import { executorLabel } from "../../../../src/view-model/words";
import type { BoardState } from "../../../../src/canvas/scan";
import type { BoardStatus } from "../../../../src/canvas/schema";
import type { HeaderCount } from "./findings-model";
import { Glyph } from "./Glyph";

/**
 * The one place a board preview URL is built: `[origin]<preview_base><view>/<file>`, plus `?rev=<hash>` for a recorded
 * revision and `theme=` to show it in one theme. In the browser the page is served by the service, so the URL stays relative to it. In the desktop app the
 * page comes from the app bundle, so `origin` is the loopback service origin the shell reported (see previewOrigin).
 */
export function previewSrc(previewBase: string, board: Pick<BoardState, "view" | "file">, rev?: string, origin = "", theme?: "light" | "dark"): string {
  const query = [rev && `rev=${encodeURIComponent(rev)}`, theme && `theme=${theme}`].filter(Boolean).join("&");
  const path = board.file.split(/[/\\]/).map(encodeURIComponent).join("/");
  return `${origin}${previewBase}${encodeURIComponent(board.view)}/${path}${query ? `?${query}` : ""}`;
}

/** The origin previews load from: the desktop shell's loopback service origin in the desktop app, else none (relative). */
export function previewOrigin(desktop: boolean, serviceOrigin: string | null | undefined): string {
  return desktop && serviceOrigin && LOOPBACK_ORIGIN.test(serviceOrigin) ? serviceOrigin : "";
}

export const STATUS_WORDS: Record<BoardStatus, { label: string; tone: "neutral" | "info" | "good" }> = {
  draft: { label: "Draft", tone: "neutral" },
  ready: { label: "Ready", tone: "info" },
  approved: { label: "Approved", tone: "good" },
};
export const PROBLEM_WORDS = {
  missing_file: { label: "File missing", short: "File missing", tone: "bad" as const },
  too_large: { label: "Too large to preview", short: "Too large", tone: "warn" as const },
};
/** "codex" reads Codex; an incoming board from an unknown task reads "a task"; one from another checkout says so. */
export const authorLabel = (author: string | undefined): string => !author || author === "task" ? "a task" : author === "checkout" ? "another checkout" : executorLabel(author);
export const taskOf = (view: string): string | null => view.startsWith("task:") ? view.slice(5) : null;
/** The checkout a plain extra view comes from (`checkout:<name>`), or null. */
export const checkoutOf = (view: string): string | null => view.startsWith("checkout:") ? view.slice(9) : null;
/** The run whose own worktree a view is (`checkout:run-<run id>`, the work the person accepted), or null. */
export const runViewOf = (view: string): string | null => /^checkout:run-(run_[a-z2-7]{10})$/.exec(view)?.[1] ?? null;
/** "checkout <name>" for another checkout, else null. A run's own view has words of its own (runCopyWords). */
const checkoutWords = (view: string): string | null => checkoutOf(view) && !runViewOf(view) ? `checkout ${checkoutOf(view)}` : null;
/** A design run's own copy (board CanvasNewDesign frame 05): the agent that drew it, "from the run's copy"; never the run's id. */
const runCopyWords = (author: string | undefined): string => !author || author === "task" || author === "checkout" ? "from the run's copy" : `${authorLabel(author)} · from the run's copy`;
/** Where an incoming board comes from, in words: the agent and task, the run's copy, or the other checkout. */
export function originWords(board: Pick<BoardState, "view" | "author">): string {
  if (runViewOf(board.view)) return runCopyWords(board.author);
  const task = taskOf(board.view), checkout = checkoutWords(board.view);
  return task ? `${authorLabel(board.author)} · task ${task}` : checkout ?? authorLabel(board.author);
}
/** Whether a board is a change waiting to come in: an incoming board, but not a design run's own copy (the design the person chose). */
export const isIncomingChange = (board: Pick<BoardState, "view" | "incoming">): boolean => !!board.incoming && !runViewOf(board.view);

/** The board's accessible name: title, origin, status and problem in words (selection is the control's pressed state). */
export function boardLabel(board: BoardState, baseTitle?: string, finding?: HeaderCount | null, build?: HeaderCount | null): string {
  const parts = [board.title || board.id];
  if (runViewOf(board.view)) parts.push(runCopyWords(undefined));
  else if (board.incoming) parts.push(`incoming from ${checkoutWords(board.view) ?? authorLabel(board.author)}`);
  parts.push(STATUS_WORDS[board.status]?.label ?? board.status);
  if (board.status_note) parts.push(board.status_note);
  if (board.variantOf && baseTitle) parts.push(`variant of ${baseTitle}`);
  if (board.problem) parts.push(PROBLEM_WORDS[board.problem].label.toLowerCase());
  if (finding) parts.push(finding.text.toLowerCase());
  if (build) parts.push(build.text.toLowerCase());
  return parts.join(", ");
}

export function BoardProblem({ board }: { board: BoardState }) {
  if (!board.problem) return null;
  const words = PROBLEM_WORDS[board.problem];
  return <div className={`cv-problem cv-problem--${words.tone}`}>
    <strong>{words.label}</strong>
    <span className="cv-cap"><code className="cv-mono">{board.file}</code>{board.problem === "missing_file" ? " is listed in canvas.json but is not in the folder." : " is over 5 MiB. It is listed but not shown or recorded."}</span>
  </div>;
}

/** Every mounted preview frame's "am I the active element" check, so the frame that holds the ring can wake the others. */
const frames = new Set<() => void>();

/** The sandboxed preview frame. Never add allow-same-origin: the board is untrusted HTML. */
export function PreviewFrame({ src, title, width, height, scale, interactive = true, inert, onFrame }: { src: string; title: string; width: number; height: number; scale: number; interactive?: boolean;
  /** Nothing in the frame can take focus. */
  inert?: boolean;
  /** Called once per mounted frame, before it loads; the returned cleanup runs when it unmounts. */
  onFrame?: (frame: HTMLIFrameElement) => () => void }) {
  const ref = useRef<HTMLIFrameElement>(null);
  useLayoutEffect(() => onFrame?.(ref.current!), []);
  // Focus inside a sandboxed frame never matches :focus on the frame, so the page cannot style it. The window blurs when focus
  // goes into the frame (and refocuses when it comes back), and the frame is then the active element: that drives the ring.
  const [held, setHeld] = useState(false);
  useEffect(() => {
    // Every frame rechecks which element is active when the window blurs (focus went into a frame) and on any focusin in the
    // page (focus went to another frame, or out to the page): a move from one frame to the next gives the window no new blur.
    let timer: ReturnType<typeof setTimeout> | undefined;
    const check = () => setHeld(document.activeElement === ref.current);
    frames.add(check);
    const into = () => { clearTimeout(timer); timer = setTimeout(check, 0); }, out = () => setHeld(false);
    window.addEventListener("blur", into); window.addEventListener("focus", out); document.addEventListener("focusin", into);
    return () => { frames.delete(check); clearTimeout(timer); window.removeEventListener("blur", into); window.removeEventListener("focus", out); document.removeEventListener("focusin", into); };
  }, []);
  // Focus moving from one frame straight into another fires nothing in the page (no blur, no focusin), so while a frame holds the
  // ring it keeps asking which element is active.
  useEffect(() => {
    if (!held) return;
    const poll = setInterval(() => frames.forEach(recheck => recheck()), 150);
    return () => clearInterval(poll);
  }, [held]);
  return <iframe ref={ref} inert={inert || undefined} className={held ? "cv-frame is-held" : "cv-frame"} src={src} title={title} sandbox="allow-scripts" referrerpolicy="no-referrer" loading="lazy"
    width={width} height={height} tabIndex={interactive ? 0 : -1} style={{ transform: `scale(${scale})` }} />;
}

export function BoardFrame({ board, previewBase, origin = "", zoom, frameWidth, live, selected, baseTitle, onSelect, position, reload = 0, comments, finding, build }: {
  board: LaidOutBoard;
  previewBase: string;
  /** The service origin previews load from in the desktop app; empty in the browser (see previewOrigin). */
  origin?: string;
  zoom: number;
  /** The width the frame renders at (the viewport preset, or the board's own width). */
  frameWidth: number;
  /** In or near the view: mount the frame. Off screen: a placeholder keeps the board's place and name. */
  live: boolean;
  selected: boolean;
  baseTitle?: string;
  onSelect: () => void;
  /** Screen position of the board's box, relative to the camera origin. */
  position: { x: number; y: number };
  /** Changes when every frame must load again (the project's canvas.json became readable again). */
  reload?: number;
  comments?: Comments;
  /** What the checks found, as the header says it: "4 blocking", "No findings"; null when no check applies. */
  finding?: HeaderCount | null;
  /** What the handoff and the built screen's comparison say: "Handed off", "3 differences", "Handoff out of date"; null when there is none. */
  build?: HeaderCount | null;
}) {
  const { key } = board, commenting = !!comments?.on;
  /** Where the pointer is, in the frame's own pixels: the board element is exactly its box. */
  const pointOf = (e: JSX.TargetedMouseEvent<HTMLElement>) => { const r = e.currentTarget.getBoundingClientRect(); return { x: (e.clientX - r.left) / zoom, y: (e.clientY - r.top) / zoom }; };
  const status = STATUS_WORDS[board.status] ?? STATUS_WORDS.draft;
  const title = board.title || board.id;
  const originText = board.incoming ? `${originWords(board)}${board.variantOf && baseTitle ? ` · variant of ${baseTitle}` : ""}` : "";
  const src = previewSrc(previewBase, board, undefined, origin);
  // A design run's own copy is the design the person chose, not a change waiting to come in: its board carries no Incoming pill (frame 05).
  const parts = headerParts(frameWidth * zoom, !!board.incoming);
  const show = runViewOf(board.view) ? { ...parts, incomingPill: false } : parts;
  const both = !!finding && !!build;
  // One pill gets the whole room; two share it. The finding pill shows only when both fit in full; otherwise the build state
  // (the one to act on) keeps the place, in full if the room for one allows, and the findings stay in the name.
  const room1 = finding || build ? headerRoom(frameWidth * zoom, show) : "none", room2 = both ? headerRoom(frameWidth * zoom, show, 2) : "none";
  const showFinding = !!finding && (both ? room2 === "full" : room1 !== "none");
  const findingRoom = both ? room2 : room1, buildRoom = both && showFinding ? room2 : room1;
  const showBuild = !!build && buildRoom !== "none";
  // The title is the board's control (a toggle button); the box selects on click too, for the mouse. The live
  // preview is not inside the button, so a selected board's frame stays its own focus stop.
  return <div className={`cv-board${selected ? " is-selected" : ""}${isIncomingChange(board) ? " is-incoming" : ""}`} data-board={key}
    style={{ transform: `translate(${position.x}px, ${position.y}px)` }} onClick={e => { if (commenting) void comments!.place(key, pointOf(e)); else onSelect(); }}
    onPointerMove={commenting ? e => { if (e.pointerType === "mouse" && !e.buttons) void comments!.point(key, pointOf(e)); } : undefined} onPointerLeave={commenting ? () => comments!.unpoint() : undefined}>
    <div className="cv-board__head">
      {show.mark && <AgentMark agent={board.author ?? "task"} size={16} labelled={false} />}
      <Button variant="text" aria-pressed={selected} aria-label={boardLabel(board, baseTitle, finding, build)} title={title}
        onBlur={commenting ? () => comments!.endPick(key) : undefined}
        onClick={e => {
          e.stopPropagation();
          if (!commenting) onSelect();
          // A click with no pointer is Enter, Space or a screen reader: it picks first, then comments.
          else if (e.detail) comments!.placeBoard(key); else comments!.enter(key);
        }}><span className="cv-board__title">{title}</span></Button>
      {finding && showFinding && <span className="cv-board__finding" data-finding=""><Pill tone={finding.tone} title={finding.text}><Glyph d={finding.glyph} />
        {findingRoom === "full" ? finding.text : <><span aria-hidden="true">{finding.short}</span><span className="sr-only">{finding.text}</span></>}</Pill></span>}
      {build && showBuild && <span className="cv-board__finding" data-build=""><Pill tone={build.tone} title={build.text}><Glyph d={build.glyph} />
        {buildRoom === "full" ? build.text : <><span aria-hidden="true">{build.short}</span><span className="sr-only">{build.text}</span></>}</Pill></span>}
      {show.incomingPill && <span className="cv-incoming">Incoming</span>}
      <span className="cv-grow" />
      {show.status && <span className="cv-board__status" title={board.status_note}><Pill tone={status.tone}>{status.label}</Pill></span>}
    </div>
    <div className="cv-board__box">
      {/* SVG width/height attributes size the box to the board at this zoom without inline lengths. */}
      <svg className="cv-sizer" aria-hidden="true" width={Math.max(1, frameWidth * zoom)} height={Math.max(1, board.h * zoom)} />
      {board.problem ? <BoardProblem board={board} />
        // Every load the page asks for is a new frame: a second load in one frame is the board's own doing (bridge-host).
        : live && board.hash ? <PreviewFrame key={`${src}:${board.hash}:${reload}:${comments?.returns[key] ?? 0}`} src={src} title={title} width={frameWidth} height={board.h} scale={zoom} interactive={selected && !commenting && !comments?.writing} inert={comments?.writing} onFrame={comments?.attach(key)} />
        : <div className="cv-placeholder" data-placeholder=""><span className="cv-cap">{live ? "Loading…" : "Preview loads when in view"}</span></div>}
    </div>
    {comments?.enabled && <CommentLayer board={board} zoom={zoom} comments={comments} />}
    {board.incoming && <span className="cv-cap cv-board__origin" title={originText}>{originText}</span>}
  </div>;
}
