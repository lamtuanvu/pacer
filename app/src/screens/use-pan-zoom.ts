/** Shared pan and zoom for pannable boards (Live board, Canvas): pointer drag, wheel, keyboard and toolbar all go through one view. */
import { useRef, useState } from "preact/hooks";
import type { RefObject } from "preact";
import { keyAction, panBy, zoomAt, ZOOM_STEP, type BoardKeyAction, type BoardView } from "./runs/live-board-view";

/** Movement, in screen pixels, before a deferred drag starts panning. */
export const DRAG_SLOP = 4;

export interface PanZoomSize { width: number; height: number }
export interface PanZoomOptions {
  viewport: RefObject<HTMLElement>;
  /** Used when the viewport cannot be measured (not laid out yet, or a test DOM). */
  fallback: PanZoomSize;
  /** The view that shows everything for this viewport size. */
  fit: (size: PanZoomSize) => BoardView;
  /** Announced when the view is fitted from the keyboard or toolbar. */
  fitMessage: string;
  /** Zoom bounds live with each board; the default is the Live board's. */
  zoom?: (view: BoardView, factor: number, cx: number, cy: number) => BoardView;
  /** Pointer drags that start on these targets do not pan (they belong to an item on the board). */
  skipDrag?: (target: Element | null) => boolean;
  /** Drags that start on these targets pan only after DRAG_SLOP pixels of movement, so a click there still reaches the item. */
  deferDrag?: (target: Element | null) => boolean;
  /** A plain wheel scrolls the page ("page", default) or pans the board ("pan"); Ctrl/Cmd wheel always zooms. */
  plainWheel?: "page" | "pan";
  /** Holds a panned view inside what is worth looking at: given the panned view, the view before it and the stage size. A fit and a zoom are not clamped. */
  clamp?: (next: BoardView, prev: BoardView, size: PanZoomSize) => BoardView;
}

export function usePanZoom({ viewport, fallback, fit, fitMessage, zoom = zoomAt, skipDrag, deferDrag, plainWheel = "page", clamp }: PanZoomOptions) {
  /** `held`: a deferred drag that has not moved DRAG_SLOP yet; `startX/startY` measure that movement. */
  const drag = useRef<{ id: number; x: number; y: number; held: boolean; startX: number; startY: number } | null>(null);
  /** Set when a drag panned, so the click that ends it does not also select what it started on. */
  const panned = useRef(false);
  const [view, setView] = useState<BoardView>({ x: 0, y: 0, k: 1 });
  const [dragging, setDragging] = useState(false);
  const [announce, setAnnounce] = useState("");
  /** How many fits there were, the person's and the screen's own (`refit`), so a caller can tell a fit's change of view from a pan's. */
  const [fits, setFits] = useState(0);
  /** The same count, current the moment a fit is asked for (the state shows it on the next render): an effect in the same commit reads this one. */
  const fitCount = useRef(0);

  const size = (): PanZoomSize => {
    const r = viewport.current?.getBoundingClientRect?.();
    return r && r.width > 0 && r.height > 0 ? { width: r.width, height: r.height } : fallback;
  };
  /** A pan by (dx, dy) screen pixels, held inside what clamp allows. */
  const pan = (dx: number, dy: number) => setView(v => { const next = panBy(v, dx, dy); return clamp ? clamp(next, v, size()) : next; });
  /** A fit the screen makes itself (on load, or when the canvas grows): a change of view like the person's Fit, but said nowhere. */
  const refit = () => { setView(fit(size())); fitCount.current++; setFits(n => n + 1); };
  const act = (a: BoardKeyAction | null) => {
    if (!a) return;
    if (a.type === "pan") { pan(a.dx, a.dy); return; }
    if (a.type === "fit") { setView(fit(size())); setAnnounce(fitMessage); fitCount.current++; setFits(n => n + 1); return; }
    const s = size();
    setView(v => {
      const next = zoom(v, a.factor, s.width / 2, s.height / 2);
      if (next !== v) setAnnounce(`Zoom ${Math.round(next.k * 100)}%`);
      return next;
    });
  };
  const onKeyDown = (e: KeyboardEvent) => {
    const a = keyAction(e);
    if (!a) return;
    e.preventDefault();
    act(a);
  };
  const onPointerDown = (e: PointerEvent) => {
    panned.current = false;
    if ((e.button ?? 0) !== 0 || skipDrag?.(e.target as Element | null)) return;
    const held = !!deferDrag?.(e.target as Element | null);
    drag.current = { id: e.pointerId, x: e.clientX, y: e.clientY, held, startX: e.clientX, startY: e.clientY };
    if (held) return;
    (e.currentTarget as Element).setPointerCapture?.(e.pointerId);
    setDragging(true);
  };
  const onPointerMove = (e: PointerEvent) => {
    const d = drag.current;
    if (!d || d.id !== e.pointerId) return;
    if (d.held) {
      if (Math.hypot(e.clientX - d.startX, e.clientY - d.startY) < DRAG_SLOP) return;
      (e.currentTarget as Element).setPointerCapture?.(e.pointerId);
      setDragging(true);
    }
    const dx = e.clientX - d.x, dy = e.clientY - d.y;
    drag.current = { ...d, held: false, x: e.clientX, y: e.clientY };
    if (dx || dy) panned.current = true;
    pan(dx, dy);
  };
  /** Swallows the click that ends a pan, so a drag across an item does not select it. */
  const onClickCapture = (e: MouseEvent) => {
    if (!panned.current) return;
    panned.current = false;
    e.stopPropagation();
    e.preventDefault();
  };
  const endDrag = (e: PointerEvent) => {
    if (drag.current?.id !== e.pointerId) return;
    drag.current = null;
    setDragging(false);
  };
  const onWheel = (e: WheelEvent) => {
    if (!(e.ctrlKey || e.metaKey)) {
      if (plainWheel !== "pan") return;
      e.preventDefault();
      pan(-e.deltaX, -e.deltaY);
      return;
    }
    e.preventDefault();
    const r = viewport.current?.getBoundingClientRect?.();
    setView(v => zoom(v, e.deltaY < 0 ? ZOOM_STEP : 1 / ZOOM_STEP, e.clientX - (r?.left ?? 0), e.clientY - (r?.top ?? 0)));
  };
  return {
    view, setView, dragging, announce, setAnnounce, size, act, fits, fitCount, refit,
    handlers: { onKeyDown, onPointerDown, onPointerMove, onPointerUp: endDrag, onPointerCancel: endDrag, onWheel, onClickCapture },
  };
}
