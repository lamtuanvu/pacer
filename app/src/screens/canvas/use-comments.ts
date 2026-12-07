/** Comments on the open canvas: comment mode, picking, the composer, the open thread, and the bridges into the boards' frames. */
import type { RefObject } from "preact";
import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { anchorFromHit, type Anchor, type ElementHit } from "../../../../src/canvas/anchor";
import type { BoardView } from "../runs/live-board-view";
import { connectFrame, type FrameBridge } from "./bridge-host";
import { boardFor, elementChanged, elementWords, isDraft, NO_GEOMETRY, numberThreads, sendPlan, type FrameGeometry, type Numbered, type ThreadFilter } from "./comment-model";
import type { LaidOutBoard } from "./CanvasStage";
import type { CanvasStore, Signal } from "../../data/canvas";
import type { StoreState } from "../../data/store";

/** Re-render when a store signal changes. */
export function useSignal<T>(s: Signal<T>): T {
  const [value, setValue] = useState(s.value);
  useEffect(() => { setValue(() => s.value); return s.subscribe(next => setValue(() => next)); }, [s]);
  return value;
}

/** Text being written, per project and thread: it outlives every refetch and remount until it is saved or discarded. */
const kept = new Map<string, string>();
/** For tests: nothing is being written. */
export const forgetText = () => kept.clear();
export function useKeptText(key: string): [string, (next: string) => void] {
  const [, redraw] = useState(0);
  return [kept.get(key) ?? "", next => { if (next) kept.set(key, next); else kept.delete(key); redraw(n => n + 1); }];
}
export const textKey = (project: string, thread = "new") => `${project}/${thread}`;

/** How often a moving pointer asks a board what is under it, and how often a board is asked where its pins are. */
const HOVER_MS = 100, LOCATE_MS = 250;

type Point = { x: number; y: number };
/** Something picked on a board: an element, or the board itself. */
export interface Pick { key: string; hit: ElementHit | null }
export interface Composing extends Pick { anchor: Anchor; point: Point; whole: boolean }
export type Comments = ReturnType<typeof useComments>;

export function useComments({ store, app, boards, view, stageRef, select, showPanel, panBy, enabled }: {
  store: CanvasStore;
  app: StoreState;
  boards: LaidOutBoard[];
  view: BoardView;
  stageRef: RefObject<HTMLElement>;
  select: (key: string) => void;
  /** Bring the Comments tab into view. */
  showPanel: () => void;
  panBy: (dx: number, dy: number) => void;
  enabled: boolean;
}) {
  const raw = useSignal(store.threads), threadsError = useSignal(store.threadsError), attachments = useSignal(store.attachments);
  const reasons = useSignal(store.queuedReason), person = useSignal(store.person), state = useSignal(store.state);
  const threads = useMemo(() => numberThreads(raw), [raw]);
  const [on, setOn] = useState(false);
  const [filter, setFilter] = useState<ThreadFilter>("open");
  const [openId, setOpenId] = useState<string | null>(null);
  const [composing, setComposing] = useState<Composing | null>(null);
  /** A keyboard pick under way, and the element under the pointer. */
  const [picking, setPicking] = useState<Pick | null>(null);
  const [hover, setHover] = useState<Pick | null>(null);
  const [geometry, setGeometry] = useState<Record<string, FrameGeometry>>({});
  const [announce, setAnnounce] = useState("");
  const [now, setNow] = useState(Date.now);
  const projectId = state?.project.id ?? "";
  const byBoard = useMemo(() => {
    const map = new Map<string, Numbered[]>();
    for (const t of threads) { const key = boardFor(t, boards)?.key; if (key) map.set(key, [...(map.get(key) ?? []), t]); }
    return map;
  }, [threads, boards]);
  const now$ = { on, byBoard, boards, geometry, picking };
  const latest = useRef(now$);
  latest.current = now$;

  // A waiting agent stops counting as one without news, and "6m ago" grows.
  useEffect(() => {
    if (!enabled) return;
    const timer = setInterval(() => setNow(Date.now()), 15_000);
    return () => clearInterval(timer);
  }, [enabled]);

  // --- Frames -----------------------------------------------------------------
  const bridges = useRef(new Map<string, FrameBridge>());
  const asking = useRef(new Map<string, { at: number; timer?: ReturnType<typeof setTimeout> }>());
  const patch = (key: string, change: (g: FrameGeometry) => FrameGeometry) => setGeometry(all => {
    const before = all[key] ?? NO_GEOMETRY, after = change(before);
    return after === before ? all : { ...all, [key]: after };
  });
  /** Ask a board where its threads' elements are, a few times a second at most. */
  const locate = (key: string) => {
    const last = asking.current.get(key) ?? { at: 0 };
    if (last.timer) return;
    asking.current.set(key, { ...last, timer: setTimeout(() => {
      asking.current.set(key, { at: Date.now() });
      const anchors = (latest.current.byBoard.get(key) ?? []).filter(t => t.anchor.selector || t.anchor.text).map(t => ({ key: t.id, anchor: t.anchor }));
      if (anchors.length) bridges.current.get(key)?.locate(anchors);
    }, Math.max(0, last.at + LOCATE_MS - Date.now())) });
  };
  useEffect(() => () => { for (const a of asking.current.values()) clearTimeout(a.timer); asking.current.clear(); }, []);
  useEffect(() => { for (const key of bridges.current.keys()) locate(key); }, [threads]);
  /** A frame mounted: connect it. The returned cleanup closes its port. */
  const attach = (key: string) => (frame: HTMLIFrameElement) => {
    const bridge = connectFrame(frame, {
      ready: () => { patch(key, g => g.scroll.x || g.scroll.y ? { ...g, scroll: { x: 0, y: 0 } } : g); locate(key); },
      size: () => locate(key),
      scroll: at => patch(key, g => g.scroll.x === at.x && g.scroll.y === at.y ? g : { ...g, scroll: at }),
      located: items => patch(key, g => ({ ...g, at: { ...g.at, ...Object.fromEntries(items.map(i => [i.key, i.at])) } })),
    });
    bridge.pick(latest.current.on);
    bridges.current.set(key, bridge);
    return () => { bridge.close(); if (bridges.current.get(key) === bridge) bridges.current.delete(key); };
  };

  // A board's script can focus its own frame and would then get what the person types: focus goes back, unless they
  // clicked or tabbed into the frame themselves.
  useEffect(() => {
    if (!enabled) return;
    let last: HTMLElement | null = null, tabbed = 0;
    const focused = (e: Event) => { const el = e.target as HTMLElement; if (el.tagName !== "IFRAME") last = el; };
    const key = (e: KeyboardEvent) => { if (e.key === "Tab") tabbed = Date.now(); };
    const blurred = () => setTimeout(() => {
      const el = document.activeElement as HTMLElement | null;
      if (el?.tagName !== "IFRAME" || !stageRef.current?.contains(el)) return;
      if (!latest.current.on && (el.matches(":hover") || Date.now() - tabbed < 500)) return;
      if (last?.isConnected) last.focus({ preventScroll: true }); else el.blur();
    });
    document.addEventListener("focusin", focused);
    document.addEventListener("keydown", key, true);
    window.addEventListener("blur", blurred);
    return () => { document.removeEventListener("focusin", focused); document.removeEventListener("keydown", key, true); window.removeEventListener("blur", blurred); };
  }, [enabled]);

  // --- Comment mode, picking and the composer -----------------------------------
  const ticket = useRef(0), returnTo = useRef<HTMLElement | null>(null);
  const board = (key: string) => latest.current.boards.find(b => b.key === key);
  const scrollOf = (key: string): Point => (latest.current.geometry[key] ?? NO_GEOMETRY).scroll;
  const setMode = (next: boolean) => {
    ticket.current++;
    latest.current.on = next;
    setOn(next);
    setHover(null);
    setPicking(null);
    for (const bridge of bridges.current.values()) bridge.pick(next);
    if (next) showPanel(); else setComposing(null);
    setAnnounce(next ? "Comment mode on. Press Enter on a board to comment on it." : "Comment mode off");
  };
  const compose = (pick: Pick, point: Point, whole = false) => {
    const b = board(pick.key);
    if (!b) return;
    const stage = stageRef.current, active = document.activeElement as HTMLElement | null;
    // Placing the open composer elsewhere keeps where focus goes back to.
    if (!composing) returnTo.current = active && active !== document.body ? active : stage;
    setComposing({ ...pick, point, whole, anchor: anchorFromHit({ view: b.view, file: b.file, board: b.id }, pick.hit, point) });
    setPicking(null);
    setHover(null);
  };
  /** A click on a board in comment mode, at a point of its frame. What is there is the board's word, so it only names the anchor. */
  const place = async (key: string, at: Point) => {
    const b = board(key), mine = ++ticket.current;
    if (!b || at.x < 0 || at.y < 0 || at.x > b.w || at.y > b.h) return;
    select(key);
    const hit = await bridges.current.get(key)?.probe(at) ?? null;
    if (mine !== ticket.current) return;
    const scroll = scrollOf(key);
    compose({ key, hit }, { x: at.x + scroll.x, y: at.y + scroll.y });
  };
  const closeComposer = (discard: boolean) => {
    if (discard) kept.delete(textKey(projectId));
    setComposing(null);
    const back = returnTo.current;
    (back?.isConnected ? back : stageRef.current)?.focus({ preventScroll: true });
  };
  /** Saves the comment; returns why it could not. */
  const save = async (text: string): Promise<string | null> => {
    if (!composing) return null;
    const result = await store.addComment(composing.anchor, text.trim());
    if (!result.ok) return result.message ?? "The comment could not be saved.";
    closeComposer(true);
    const immediate = state?.project.sendMode === "immediate";
    setAnnounce(!immediate ? "Comment saved as a draft" : result.thread && isDraft(result.thread) ? "Comment saved as a draft; it could not be sent" : result.thread?.delivery === "queued" ? "Comment queued" : "Comment sent");
    return null;
  };
  const lastHover = useRef(0), hovering = useRef(false);
  const point = async (key: string, at: Point) => {
    if (!latest.current.on || hovering.current || Date.now() - lastHover.current < HOVER_MS) return;
    lastHover.current = Date.now();
    hovering.current = true;
    const mine = ticket.current, hit = await bridges.current.get(key)?.probe(at) ?? null;
    hovering.current = false;
    if (latest.current.on && mine === ticket.current) setHover(hit ? { key, hit } : null);
  };
  /** Enter on a board's title: start picking its elements, then comment on the picked one. */
  const enter = (key: string) => {
    const p = latest.current.picking;
    if (p?.key === key) { ticket.current++; compose(p, p.hit ? { x: p.hit.rect.x + p.hit.rect.w / 2, y: p.hit.rect.y + p.hit.rect.h / 2 } : { x: 0, y: 0 }, !p.hit); return; }
    select(key);
    setHover(null);
    setPicking({ key, hit: null });
    setAnnounce("Whole board. Arrow down for its elements, Enter to comment.");
  };
  /** A click on a board's title comments on the whole board. */
  const placeBoard = (key: string) => { ticket.current++; select(key); compose({ key, hit: null }, { x: 0, y: 0 }, true); };
  const stepping = useRef(false);
  const step = async (by: 1 | -1) => {
    const p = latest.current.picking;
    if (!p || stepping.current || (by < 0 && !p.hit)) return;
    stepping.current = true;
    const hit = await bridges.current.get(p.key)?.step(p.hit?.selector ?? null, by);
    stepping.current = false;
    if (latest.current.picking !== p) return;
    if (hit) { setPicking({ key: p.key, hit }); setAnnounce(elementWords(hit)); }
    else if (hit === null && by < 0) { setPicking({ key: p.key, hit: null }); setAnnounce("Whole board"); }
    else setAnnounce(hit === null && p.hit ? "Last element" : "This board offers no elements. Enter comments on the whole board.");
  };
  const endPick = (key: string) => setPicking(p => p?.key === key ? null : p);
  /** The canvas's comment keys; true when the key was one. */
  const onKey = (e: KeyboardEvent): boolean => {
    if (!enabled || e.ctrlKey || e.metaKey || e.altKey) return false;
    if (latest.current.picking && (e.key === "ArrowDown" || e.key === "ArrowUp")) { void step(e.key === "ArrowDown" ? 1 : -1); return true; }
    if (e.key === "c" || e.key === "C") { setMode(!latest.current.on); return true; }
    if (e.key === "[" || e.key === "]") {
      const pins = [...stageRef.current?.querySelectorAll<HTMLElement>("[data-pin]") ?? []], at = pins.indexOf(document.activeElement as HTMLElement);
      pins[at < 0 ? (e.key === "]" ? 0 : pins.length - 1) : (at + (e.key === "]" ? 1 : pins.length - 1)) % pins.length]?.focus();
      return true;
    }
    if (e.key !== "Escape" || !latest.current.on) return false;
    if (latest.current.picking) { setPicking(null); setAnnounce("Picking stopped"); } else setMode(false);
    return true;
  };
  /** Focus inside the canvas moves the canvas to it: a pin or a title may be out of view. */
  const reveal = (el: HTMLElement) => {
    const box = stageRef.current?.getBoundingClientRect?.(), r = el.getBoundingClientRect?.();
    if (!box || !r || el === stageRef.current || el.tagName === "IFRAME" || el.closest("[data-composer]")) return;
    const pad = 48;
    const off = (low: number, high: number, min: number, max: number) => high < min || low > max ? min + pad - low : 0;
    const dx = off(r.left, r.right, box.left, box.right), dy = off(r.top, r.bottom, box.top, box.bottom);
    if (dx || dy) panBy(dx, dy);
  };

  // --- Threads ----------------------------------------------------------------
  const openThread = (id: string | null) => {
    setOpenId(id);
    const t = threads.find(x => x.id === id);
    if (!t) return;
    if (filter !== "all" && (t.state === "resolved") !== (filter === "resolved")) setFilter("all");
    const key = boardFor(t, boards)?.key;
    if (key) select(key);
    showPanel();
  };
  const changed = (t: Numbered) => elementChanged(t, geometry[boardFor(t, boards)?.key ?? ""] ?? NO_GEOMETRY);
  const reasonFor = (v: string): string => reasons[v] ?? app.snapshot?.attention?.find(i => i.id === `canvas_delivery:${projectId}/${v}`)?.detail ?? "They arrive at the agent's next turn.";
  const authorOf = (task: string): string | undefined => boards.find(b => b.view === `task:${task}`)?.author ?? app.snapshot?.tasks.find(t => t.id === task)?.executor ?? undefined;

  // Another project: nothing of this one stays open.
  useEffect(() => { setOpenId(null); setComposing(null); setPicking(null); setHover(null); setGeometry({}); }, [projectId]);

  const composedBoard = composing && boards.find(b => b.key === composing.key);
  return {
    enabled, store, threads, threadsError, attachments, person, projectId, sendMode: state?.project.sendMode ?? "batch", now, announce,
    on, setMode, filter, setFilter, openId, openThread, byBoard, geometry, changed, reasonFor, authorOf, plan: sendPlan(threads, attachments),
    composing, composedBoard, closeComposer, save, place, placeBoard, point, unpoint: () => setHover(null), enter, endPick, onKey, reveal, attach,
    /** What is outlined on its board: the element, or the whole board; a bare point has only its pin. */
    outline: composing ? (composing.hit || composing.whole ? composing : null) : picking ?? hover,
    /** Where the composer belongs, in the stage's pixels. */
    composePoint: composing && composedBoard ? { x: view.x + (composedBoard.x + composing.point.x - scrollOf(composing.key).x) * view.k, y: view.y + (composedBoard.y + composing.point.y - scrollOf(composing.key).y) * view.k } : null,
  };
}
