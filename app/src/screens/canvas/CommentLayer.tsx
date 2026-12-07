/** What comments draw over one board, outside its frame: pins, the outline of a picked element, and the pin being placed. */
import { Button } from "../../ds/Button";
import { CommentPin } from "../../ds/CommentPin";
import { elementParts, NO_GEOMETRY, nextInPin, numberWords, outlineRect, placePins, threadName, firstWords } from "./comment-model";
import type { LaidOutBoard } from "./CanvasStage";
import type { Comments } from "./use-comments";

const NAME_ROOM = 20;

export function CommentLayer({ board, zoom, comments: c }: { board: LaidOutBoard; zoom: number; comments: Comments }) {
  const g = c.geometry[board.key] ?? NO_GEOMETRY;
  const threads = (c.byBoard.get(board.key) ?? []).filter(t => t.state !== "resolved" || c.filter !== "open" || t.id === c.openId);
  const { pins, unplaced } = placePins(threads, board, zoom, g, c.openId);
  const openN = c.threads.find(t => t.id === c.openId)?.n ?? 0;
  const pick = c.outline?.key === board.key ? c.outline : null;
  const parts = pick?.hit ? elementParts(pick.hit) : null;
  const box = pick && (pick.hit ? outlineRect(pick.hit.rect, board, zoom, g.scroll) : { x: 0, y: 0, w: board.w * zoom, h: board.h * zoom });
  const placing = c.composing?.key === board.key ? placePins([{ id: "new", anchor: { boardX: c.composing.point.x, boardY: c.composing.point.y } } as never], board, zoom, { at: { new: { ...c.composing.point, found: "element" } }, scroll: g.scroll }, null).pins[0] : null;
  const title = board.title || board.id;
  // The composer on this board says so itself.
  if (c.away.has(board.key)) return c.composing?.key === board.key ? null : <div className="cv-pins"><div className="cv-away"><span>Another page. Comments are paused.</span><Button size="xs" onClick={e => { e.stopPropagation(); c.bringBack(board.key); }}>Back to {title}</Button></div></div>;
  // A board has its own colours, whatever the canvas's theme: what is drawn over it always looks the same.
  return <div className="cv-pins">
    {box && <div className="cv-outlines" data-theme="light" aria-hidden="true">
      <svg className="cv-outline" width={Math.max(1, box.w)} height={Math.max(1, box.h)} style={{ transform: `translate(${box.x}px, ${box.y}px)` }} />
      <span className="cv-outline__name" style={{ transform: `translate(${parts ? box.x : 0}px, ${Math.max(0, box.y - NAME_ROOM)}px)` }}>{parts ? `${parts.tag}${parts.text ? ` · ${parts.text}` : ""}` : "Whole board"}</span>
    </div>}
    {pins.map(p => {
      const first = p.threads[0]!, several = p.threads.length > 1, selected = p.threads.some(t => t.id === c.openId);
      const label = several ? `${p.threads.length} comments, ${numberWords(p.threads.map(t => t.n))}. ${firstWords(nextInPin(p.threads, openN))}` : threadName(first, p.changed);
      return <CommentPin key={first.id} data-pin={p.threads.map(t => t.id).join(" ")} label={several ? p.threads.length : first.n} several={several} changed={p.changed} selected={selected}
        tone={p.threads.every(t => t.state === "resolved") ? "resolved" : p.threads.every(t => t.state !== "open") ? "addressed" : "open"}
        aria-label={label} title={label} style={{ transform: `translate(${p.left}px, ${p.top}px)` }}
        onClick={e => { e.stopPropagation(); c.openThread(nextInPin(p.threads, openN).id); }} />;
    })}
    {placing && <span style={{ transform: `translate(${placing.left}px, ${placing.top}px)` }}><CommentPin label="+" tone="new" /></span>}
    {unplaced.length > 0 && <span className="cv-unplaced" data-theme="light"><Button size="xs" aria-label={`${unplaced.length} not placed. Comment ${numberWords(unplaced.map(t => t.n))}`} title={unplaced.every(t => c.changed(t)) ? "The element these pointed at is gone and their place is off the board" : "Their saved place is outside the part of the board that shows"}
      onClick={e => { e.stopPropagation(); c.openThread(nextInPin(unplaced, openN).id); }}>{unplaced.length} not placed</Button></span>}
  </div>;
}
