/** A pannable, zoomable SVG board: pointer drag, Ctrl/Cmd wheel, keyboard and toolbar all go through the same view math (usePanZoom). */
import { useEffect, useRef } from "preact/hooks";
import type { ComponentChildren } from "preact";
import { Button } from "../../ds/Button";
import { fitView, keyAction, revealRect, ZOOM_STEP } from "./live-board-view";
import { usePanZoom } from "../use-pan-zoom";

const FALLBACK_VIEWPORT = { width: 960, height: 540 };

export function BoardViewport({ content, resetKey, markerId, ariaLabel, reveal, children }: {
  content: { width: number; height: number };
  /** The view fits once per key (a run); later refreshes keep the view the person set. */
  resetKey: string;
  markerId: string;
  ariaLabel: string;
  /** Pan so this rectangle (board coordinates) is in view; a new object asks again. */
  reveal?: { x: number; y: number; w: number; h: number } | null;
  children: ComponentChildren;
}) {
  const viewportRef = useRef<HTMLDivElement>(null);
  const fittedFor = useRef<string | null>(null);
  const { view, setView, dragging, announce, size, act, handlers } = usePanZoom({
    viewport: viewportRef,
    fallback: FALLBACK_VIEWPORT,
    fit: s => fitView(content, s),
    fitMessage: "Board fitted to the window",
    skipDrag: t => !!t?.closest?.("[data-agent]"),
  });
  useEffect(() => {
    if (fittedFor.current !== resetKey) { fittedFor.current = resetKey; setView(fitView(content, size())); }
    // eslint-disable-next-line react-hooks/exhaustive-deps -- fit once per key
  }, [resetKey, content.width, content.height]);

  useEffect(() => {
    if (reveal) setView(v => revealRect(v, reveal, size()));
    // eslint-disable-next-line react-hooks/exhaustive-deps -- once per request
  }, [reveal]);

  const pct = Math.round(view.k * 100);
  return (
    <>
      <div className="lb-toolbar" role="group" aria-label="Board view">
        <Button size="sm" onClick={() => act({ type: "zoom", factor: 1 / ZOOM_STEP })}>Zoom out</Button>
        <Button size="sm" onClick={() => act({ type: "zoom", factor: ZOOM_STEP })}>Zoom in</Button>
        <Button size="sm" variant="quiet" onClick={() => act({ type: "fit" })}>Fit board</Button>
        <span className="lb-cap" data-zoom>{pct}%</span>
        {/* The same pans the arrow keys make, for people who cannot drag or use the keyboard on the board */}
        <Button size="sm" variant="quiet" onClick={() => act(keyAction({ key: "ArrowLeft" }))}>Pan left</Button>
        <Button size="sm" variant="quiet" onClick={() => act(keyAction({ key: "ArrowRight" }))}>Pan right</Button>
        <Button size="sm" variant="quiet" onClick={() => act(keyAction({ key: "ArrowUp" }))}>Pan up</Button>
        <Button size="sm" variant="quiet" onClick={() => act(keyAction({ key: "ArrowDown" }))}>Pan down</Button>
      </div>
      <p className="lb-cap" id={`${markerId}-hint`}>Drag to pan, or use the pan buttons. With the board focused, arrow keys pan (Shift for further), + and - zoom, 0 fits the board.</p>
      <p className="sr-only" role="status" aria-live="polite">{announce}</p>
      <div
        ref={viewportRef}
        className={`lb-viewport${dragging ? " is-dragging" : ""}`}
        tabIndex={0}
        role="group"
        aria-roledescription="pannable board"
        aria-label={ariaLabel}
        aria-describedby={`${markerId}-hint`}
        {...handlers}
      >
        <svg className="lb-svg" xmlns="http://www.w3.org/2000/svg">
          <defs>
            <marker id={`${markerId}-arrow`} markerWidth="8" markerHeight="8" refX="7" refY="4" orient="auto">
              <path className="lb-arrow" d="M0 0 L8 4 L0 8 z" />
            </marker>
          </defs>
          <g className="lb-world" data-world transform={`translate(${view.x} ${view.y}) scale(${view.k})`}>{children}</g>
        </svg>
      </div>
    </>
  );
}
