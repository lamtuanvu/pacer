/** The pannable canvas: boards at their index positions, incoming boards beside their base, frames only for boards in view. */
import type { ComponentChildren, JSX, RefObject } from "preact";
import type { BoardState } from "../../../../src/canvas/scan";
import { Kbd } from "../../ds/Kbd";
import { Pill } from "../../ds/Pill";
import { Glyph } from "./Glyph";
import type { BoardView } from "../runs/live-board-view";
import { BoardFrame } from "./BoardFrame";
import type { Comments } from "./use-comments";
import type { HeaderCount } from "./findings-model";
import { placeIncoming, sectionTitle, visibleBoards } from "./canvas-layout";

export type LaidOutBoard = BoardState & { key: string; frameWidth: number };
export const boardKeyOf = (b: Pick<BoardState, "view" | "id">): string => `${b.view}/${b.id}`;

/** Vertical room a board's title and caption take above and below its box, so rows count as one row with them. */
const ROW_SLACK = 48;

/**
 * Canvas positions: base boards where the index puts them, at their frame width; each incoming board beside the base
 * board it changes or varies (same id, else variantOf), or right of everything when it has none. A board drawn wider
 * than its index width (a viewport preset) pushes the boards to its right in the same row by the extra width, so it
 * never covers a neighbour, its title or a section label (ruling R23).
 */
export function layoutBoards(boards: BoardState[], frameWidth: (b: BoardState) => number): LaidOutBoard[] {
  const bases = boards.filter(b => !b.incoming);
  const sameRow = (a: BoardState, b: BoardState) => a.y < b.y + b.h + ROW_SLACK && b.y < a.y + a.h + ROW_SLACK;
  const shift = (b: BoardState) => bases.reduce((sum, o) => o !== b && sameRow(o, b) && o.x + o.w <= b.x ? sum + Math.max(0, frameWidth(o) - o.w) : sum, 0);
  const out: LaidOutBoard[] = bases.map(b => ({ ...b, x: b.x + shift(b), key: boardKeyOf(b), frameWidth: frameWidth(b), w: frameWidth(b) }));
  const base = (b: BoardState) => out.find(o => !o.incoming && o.id === b.id) ?? (b.variantOf ? out.find(o => !o.incoming && o.id === b.variantOf) : undefined);
  for (const b of boards.filter(b => b.incoming)) {
    const w = frameWidth(b), at = placeIncoming(base(b), out, { w, h: b.h });
    out.push({ ...b, ...at, w, key: boardKeyOf(b), frameWidth: w });
  }
  return out;
}

/**
 * One label per section, above its first base board. The count includes the incoming boards that sit with it:
 * those changing or varying one of its boards, or naming the section themselves.
 */
export function sectionAnchors(boards: LaidOutBoard[], titles: Map<string, string>): { id: string; title: string; count: number; x: number; y: number }[] {
  const groups = new Map<string, LaidOutBoard[]>();
  for (const b of boards) if (!b.incoming && b.section) groups.set(b.section, [...(groups.get(b.section) ?? []), b]);
  const sectionOf = (b: LaidOutBoard): string | undefined => {
    const base = boards.find(o => !o.incoming && (o.id === b.id || o.id === b.variantOf));
    return base?.section ?? b.section;
  };
  return [...groups].map(([id, list]) => ({
    id, title: sectionTitle(titles, id), count: list.length + boards.filter(b => b.incoming && sectionOf(b) === id).length,
    x: Math.min(...list.map(b => b.x)), y: Math.min(...list.map(b => b.y)),
  }));
}

/** A branch that failed and wrote no board: its slot sits where the board would have, in canvas units. */
export interface FailedSlot { branch: string; x: number; y: number; w: number; h: number; agent?: string;
  /** A variant the person did not choose (board CanvasNewDesign frame 04): a neutral slot, named by its board, never a failure. */
  notChosen?: { title: string; chose: string } }
/** What a variant the person did not choose says on the canvas. */
export const notChosenWords = (chose: string): string => `You chose variant ${chose}, so the run went on without this one.`;

/** A variant of a new run that is still being drawn (board CanvasStart): its placeholder sits where its board will arrive. */
export interface DrawingSlot { branch: string; title: string; caption: string; state: "waiting" | "drawing" | "arriving"; x: number; y: number; w: number; h: number; agent?: string }
const DRAWING_WORDS: Record<DrawingSlot["state"], { label: string; tone: "info" | "neutral" }> = { drawing: { label: "Drawing", tone: "info" }, waiting: { label: "Waiting", tone: "neutral" }, arriving: { label: "Arriving", tone: "info" } };

export function CanvasStage({ boards, failed = [], drawing = [], previewBase, origin, view, viewport, stageRef, handlers, dragging, selected, onSelect, sections, label, theme, reload = 0, comments, findingFor, buildFor, children }: {
  boards: LaidOutBoard[];
  /** Branches of the project's run that failed; each gets a slot that says so. */
  failed?: FailedSlot[];
  /** Variants of a new run still being drawn; each gets a placeholder until its board arrives. */
  drawing?: DrawingSlot[];
  previewBase: string;
  origin: string;
  view: BoardView;
  viewport: { width: number; height: number };
  stageRef: RefObject<HTMLElement>;
  handlers: Pick<JSX.HTMLAttributes<HTMLElement>, "onKeyDown" | "onPointerDown" | "onPointerMove" | "onPointerUp" | "onPointerCancel" | "onWheel" | "onClickCapture">;
  dragging: boolean;
  selected: string | null;
  onSelect: (key: string) => void;
  sections: Map<string, string>;
  label: string;
  /** The stage's own colour theme: `data-theme` scopes the token set, so it holds whatever the app's theme is. */
  theme: "light" | "dark";
  /** Changes when every frame must load again (canvas.json became readable again). */
  reload?: number;
  comments?: Comments;
  /** What the checks found for a board, as its header says it; null when no check applies. */
  findingFor?: (board: LaidOutBoard) => HeaderCount | null;
  /** What the board's handoff and built-screen comparison say, as its header says it; null when it has no handoff. */
  buildFor?: (board: LaidOutBoard) => HeaderCount | null;
  /** Drawn over the canvas, in screen pixels (the comment composer). */
  children?: ComponentChildren;
}) {
  const live = new Set(visibleBoards(boards, { x: view.x, y: view.y, zoom: view.k }, { w: viewport.width, h: viewport.height }).map(b => b.key));
  const titles = new Map(boards.filter(b => !b.incoming).map(b => [b.id, b.title || b.id]));
  return <section ref={stageRef} className={`cv-stage${dragging ? " is-dragging" : ""}${comments?.on ? " is-commenting" : ""}${comments?.writing ? " is-writing" : ""}`} data-theme={theme} data-stage="" tabIndex={0}
    aria-label={label} aria-roledescription="canvas" {...handlers} onFocusIn={e => comments?.reveal(e.target as HTMLElement)}>
    <div className="cv-world" data-world="" style={{ transform: `translate(${view.x}px, ${view.y}px)` }}>
      {sectionAnchors(boards, sections).map(s => <div key={s.id} className="cv-section" style={{ transform: `translate(${s.x * view.k}px, ${s.y * view.k}px)` }}>
        <span className="cv-section__label"><span className="cv-label">{s.title}</span><span className="cv-cap"> · {s.count} {s.count === 1 ? "board" : "boards"}</span></span>
      </div>)}
      {boards.map(b => <BoardFrame key={b.key} board={b} previewBase={previewBase} origin={origin} zoom={view.k} frameWidth={b.frameWidth} live={live.has(b.key)} reload={reload} comments={comments} finding={findingFor?.(b) ?? null} build={buildFor?.(b) ?? null}
        selected={selected === b.key} baseTitle={b.variantOf ? titles.get(b.variantOf) : b.incoming ? titles.get(b.id) : undefined}
        onSelect={() => onSelect(b.key)} position={{ x: b.x * view.k, y: b.y * view.k }} />)}
      {drawing.map(d => <div key={`drawing-${d.branch}`} className="cv-board cv-drawing" data-drawing-branch={d.branch} data-drawing-state={d.state} style={{ transform: `translate(${d.x * view.k}px, ${d.y * view.k}px)` }}>
        <div className="cv-board__head"><span className="cv-board__title">{d.title}</span>{d.agent && <span className="cv-cap">{d.agent}</span>}<span className="cv-grow" /><Pill tone={DRAWING_WORDS[d.state].tone}>{DRAWING_WORDS[d.state].label}</Pill></div>
        <div className="cv-board__box cv-drawing__box">
          <svg className="cv-sizer" aria-hidden="true" width={Math.max(1, d.w * view.k)} height={Math.max(1, d.h * view.k)} />
          <div className="cv-placeholder cv-drawing__body" aria-hidden="true"><span className="pc-skeleton__block cv-sk--title" /><span className="pc-skeleton__block cv-sk--wide" /><span className="pc-skeleton__block cv-sk--mid" /><span className="pc-skeleton__block cv-sk--block" /><span className="pc-skeleton__block cv-sk--short" /></div>
          <span className="cv-drawing__caption cv-cap" title={d.caption}>{d.caption}</span>
        </div>
      </div>)}
      {failed.map(f => f.notChosen ? <div key={f.branch} className="cv-board cv-failed cv-failed--none" data-not-chosen-branch={f.branch} role="group"
        aria-label={`${f.notChosen.title}${f.agent ? `, ${f.agent}` : ""}, not chosen`} style={{ transform: `translate(${f.x * view.k}px, ${f.y * view.k}px)` }}>
        <div className="cv-board__head"><span className="cv-board__title">{f.notChosen.title}</span>{f.agent && <Pill tone="neutral">{f.agent}</Pill>}<span className="cv-grow" /><Pill tone="neutral">Not chosen</Pill></div>
        <div className="cv-board__box cv-failed__box">
          <svg className="cv-sizer" aria-hidden="true" width={Math.max(1, f.w * view.k)} height={Math.max(1, f.h * view.k)} />
          <div className="cv-placeholder cv-failed__text"><strong>Not chosen</strong><span title={notChosenWords(f.notChosen.chose)}>{notChosenWords(f.notChosen.chose)}</span></div>
        </div>
      </div> : <div key={f.branch} className="cv-board cv-failed" data-failed-branch={f.branch} style={{ transform: `translate(${f.x * view.k}px, ${f.y * view.k}px)` }}>
        <div className="cv-board__head"><span className="cv-board__title">Branch {f.branch}</span>{f.agent && <span className="cv-cap">{f.agent}</span>}<span className="cv-grow" /><Pill tone="bad">Failed</Pill></div>
        <div className="cv-board__box cv-failed__box">
          <svg className="cv-sizer" aria-hidden="true" width={Math.max(1, f.w * view.k)} height={Math.max(1, f.h * view.k)} />
          <div className="cv-placeholder cv-failed__text"><strong title={`Branch ${f.branch} failed`}><Glyph d="M6 6l12 12M18 6L6 18" />Branch {f.branch} failed</strong><span title="No board was written. The run goes on with the others.">No board was written. The run goes on with the others.</span></div>
        </div>
      </div>)}
    </div>
    <p className="cv-hint cv-cap" aria-hidden="true">Drag or arrow keys to pan · <Kbd size="sm">+</Kbd> <Kbd size="sm">−</Kbd> zoom · <Kbd size="sm">0</Kbd> fits{comments?.enabled && <> · <Kbd size="sm">C</Kbd> comment</>}</p>
    {children}
  </section>;
}
