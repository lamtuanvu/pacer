/** Comments on the open canvas: comment mode, picking, the composer, the open thread, and the bridges into the boards' frames. */
import type { RefObject } from "preact";
import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { anchorFromHit, type Anchor, type ElementHit } from "../../../../src/canvas/anchor";
import type { BoardView } from "../runs/live-board-view";
import { connectFrame, type FrameBridge } from "./bridge-host";
import { agentName, boardFor, elementChanged, elementWords, textChanged, groupOf, isDraft, isStarting, listener, NO_GEOMETRY, numberThreads, sendPlan, STARTING, type FrameGeometry, type GroupId, type Numbered, type ThreadFilter } from "./comment-model";
import type { DeliveryState } from "../../../../src/canvas/comments";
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
const kept = new Map<string, string>(), watchers = new Set<() => void>();
/** A reload or a closed tab would lose it: the browser asks first. */
const askToLeave = (e: Event) => e.preventDefault();
function guardText() { if (kept.size) window.addEventListener("beforeunload", askToLeave); else window.removeEventListener?.("beforeunload", askToLeave); }
function keep(key: string, text: string) { if (text) kept.set(key, text); else kept.delete(key); guardText(); for (const w of [...watchers]) w(); }
/** For tests: nothing is being written. */
export const forgetText = () => kept.clear();
export function useKeptText(key: string): [string, (next: string) => void] {
  const [, redraw] = useState(0);
  // Every box on this text is drawn again, whoever changed it.
  useEffect(() => { const w = () => redraw(n => n + 1); watchers.add(w); return () => { watchers.delete(w); }; }, []);
  return [kept.get(key) ?? "", next => keep(key, next)];
}
export const textKey = (project: string, thread = "new") => `${project}/${thread}`;

/** What takes typing, and where the person is writing: stepping between a box and its buttons is part of it. */
const FIELD = "textarea,input,select,[contenteditable]:not([contenteditable=false])", WRITING = ".cv-thread-item.is-open,[data-composer]";
const isWriting = (el: HTMLElement | null) => !!el && (!!el.matches?.(FIELD) || !!el.closest?.(WRITING));
/** How often a moving pointer asks a board what is under it, and how often a board is asked where its pins are. */
const HOVER_MS = 100, LOCATE_MS = 250;

const NEWS: Partial<Record<DeliveryState, string>> = { delivered: "delivered", read: "read by the agent", addressed: "addressed" };

type Point = { x: number; y: number };
/** Something picked on a board: an element, or the board itself. */
export interface Pick { key: string; hit: ElementHit | null }
export interface Composing extends Pick { anchor: Anchor; point: Point; whole: boolean }
export type Comments = ReturnType<typeof useComments>;

export function useComments({ store, app, boards, view, stageRef, select, showPanel, panBy, enabled, stepsOver = [] }: {
  /** Tasks of the design run's steps that are over: their views take no more comments. */
  stepsOver?: readonly string[];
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
  const reasons = useSignal(store.queuedReason), refused = useSignal(store.refused), state = useSignal(store.state);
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
  /** Boards whose frame went to another page, and how often each was brought back. */
  const [away, setAway] = useState<ReadonlySet<string>>(new Set<string>());
  const [returns, setReturns] = useState<Record<string, number>>({});
  /** The person is writing in the page. */
  const [writing, setWriting] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  /** Writes under way, by what they write: each once at a time, however often or wherever its button is pressed. */
  const flying = useRef(new Set<string>());
  const [busy, setBusy] = useState<ReadonlySet<string>>(new Set<string>());
  const once = async <T,>(key: string, work: () => Promise<T>): Promise<T | null> => {
    if (flying.current.has(key)) return null;
    flying.current.add(key);
    setBusy(new Set(flying.current));
    try { return await work(); } finally { flying.current.delete(key); setBusy(new Set(flying.current)); }
  };
  const [now, setNow] = useState(Date.now);
  const projectId = state?.project.id ?? "";
  const byBoard = useMemo(() => {
    const map = new Map<string, Numbered[]>();
    for (const t of threads) { const key = boardFor(t, boards)?.key; if (key) map.set(key, [...(map.get(key) ?? []), t]); }
    return map;
  }, [threads, boards]);
  const now$ = { on, byBoard, boards, geometry, picking, composing };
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
  const gone = useRef(new Set<string>());
  const setGone = (key: string, is: boolean) => {
    if (gone.current.has(key) === is) return;
    if (is) gone.current.add(key); else gone.current.delete(key);
    setAway(new Set(gone.current));
  };
  const titleOf = (key: string) => { const b = latest.current.boards.find(x => x.key === key); return b?.title || b?.id || key; };
  /** A frame mounted: connect it. The returned cleanup closes its port. */
  const attach = (key: string) => (frame: HTMLIFrameElement) => {
    setGone(key, false);
    const bridge = connectFrame(frame, {
      ready: () => { patch(key, g => g.scroll.x || g.scroll.y ? { ...g, scroll: { x: 0, y: 0 } } : g); locate(key); },
      size: () => locate(key),
      scroll: at => patch(key, g => g.scroll.x === at.x && g.scroll.y === at.y ? g : { ...g, scroll: at }),
      left: () => {
        setGone(key, true);
        setPicking(p => p?.key === key ? null : p);
        setHover(h => h?.key === key ? null : h);
        setAnnounce(`${titleOf(key)} shows another page. Comments are paused.`);
      },
      located: items => patch(key, g => ({ ...g, at: { ...g.at, ...Object.fromEntries(items.map(i => [i.key, i.at])) } })),
    });
    bridge.pick(latest.current.on);
    bridges.current.set(key, bridge);
    return () => { bridge.close(); if (bridges.current.get(key) === bridge) { bridges.current.delete(key); setGone(key, false); } };
  };

  /** Outlines an element of a board (a finding's), through its frame's bridge; null clears it. */
  const highlight = (key: string, selector: string | null) => { bridges.current.get(key)?.highlight(selector); };

  /** Load a board's own page in its frame again. */
  const bringBack = (key: string) => {
    setGone(key, false);
    setReturns(all => ({ ...all, [key]: (all[key] ?? 0) + 1 }));
    setAnnounce(`${titleOf(key)} is back`);
    // The button that did it is gone with the notice.
    if (!latest.current.composing) stageRef.current?.focus({ preventScroll: true });
  };
  /** Whether a board can be commented on now; says why not. */
  const commentableBoard = (key: string): boolean => {
    if (!gone.current.has(key)) return true;
    setAnnounce(`${titleOf(key)} shows another page. Go back to comment on it.`);
    return false;
  };

  // A board's script can focus its own frame and would then get what the person types. While they write in the page no
  // frame takes the pointer, a tab stop or focus, so what takes it is a board: focus goes back. Otherwise it goes back
  // unless the pointer is on the frame, or Tab was pressed and landed nowhere in the page.
  useEffect(() => {
    if (!enabled) return;
    let last: HTMLElement | null = null, tabbed = 0;
    // Focus in a frame makes the browser scroll the frame into view, which on a phone is the page. Where the person had it is noted
    // while no frame has the focus, and put back when the focus goes back.
    const tops = new Map<Element, number>();
    const scrolled = (e: Event) => {
      const el = ((e.target as Document).scrollingElement ?? e.target) as Element | null;
      if (el && document.activeElement?.tagName !== "IFRAME" && el.contains?.(stageRef.current)) tops.set(el, el.scrollTop);
    };
    const focused = (e: Event) => { const el = e.target as HTMLElement; if (el.tagName !== "IFRAME") { last = el; tabbed = 0; setWriting(isWriting(el)); } };
    const key = (e: KeyboardEvent) => { if (e.key === "Tab") tabbed = Date.now(); };
    // Only once the browser has settled where focus went: moving it back any earlier leaves the keys with the board.
    const blurred = () => setTimeout(() => {
      const el = document.activeElement as HTMLElement | null;
      if (el?.tagName !== "IFRAME" || !stageRef.current?.contains(el)) {
        if (!isWriting(el)) setWriting(false);
        // Focus went nowhere: the box it left has no claim to what comes next.
        if (!el || el === document.body) last = null;
        return;
      }
      const typing = isWriting(last) && last!.isConnected;
      if (!latest.current.on && !typing && (el.matches(":hover") || Date.now() - tabbed < 500)) return;
      for (const [at, top] of tops) if (at.scrollTop !== top) at.scrollTop = top;
      if (last?.isConnected) last.focus({ preventScroll: true }); else el.blur();
    });
    document.addEventListener("focusin", focused);
    document.addEventListener("scroll", scrolled, true);
    document.addEventListener("keydown", key, true);
    document.addEventListener("focusout", blurred);
    window.addEventListener("blur", blurred);
    return () => { document.removeEventListener("focusout", blurred); document.removeEventListener("focusin", focused); document.removeEventListener("scroll", scrolled, true); document.removeEventListener("keydown", key, true); window.removeEventListener("blur", blurred); };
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
    setSaveError(null);
    if (!latest.current.composing) returnTo.current = active && active !== document.body ? active : stage;
    setComposing({ ...pick, point, whole, anchor: anchorFromHit({ view: b.view, file: b.file, board: b.id }, pick.hit, point) });
    setPicking(null);
    setHover(null);
  };
  /** A click on a board in comment mode, at a point of its frame. What is there is the board's word, so it only names the anchor. */
  const place = async (key: string, at: Point) => {
    const b = board(key), mine = ++ticket.current;
    if (!b || at.x < 0 || at.y < 0 || at.x > b.w || at.y > b.h) return;
    select(key);
    if (!commentableBoard(key)) return;
    const started = document.activeElement as HTMLElement | null;
    // A frame closed off for the composer already open says nothing of what is in it.
    if (writing) { setWriting(false); await new Promise(done => setTimeout(done, 50)); }
    const hit = await bridges.current.get(key)?.probe(at) ?? null;
    // A slow board must not take the composer, or its focus, from a field the person moved to meanwhile.
    const now = document.activeElement as HTMLElement | null;
    if (now !== started && isWriting(now) && !now?.closest?.("[data-composer]")) return;
    if (mine !== ticket.current || !commentableBoard(key)) return;
    const scroll = scrollOf(key);
    compose({ key, hit }, { x: at.x + scroll.x, y: at.y + scroll.y });
  };
  const closeComposer = (discard: boolean) => {
    if (discard) keep(textKey(projectId), "");
    setComposing(null);
    const back = returnTo.current;
    (back?.isConnected ? back : stageRef.current)?.focus({ preventScroll: true });
  };
  /** Saves the comment; `saveError` says why it could not. */
  const save = async (text: string): Promise<void> => {
    const mine = composing, key = textKey(projectId);
    if (!mine || gone.current.has(mine.key)) return;
    setSaveError(null);
    const result = await once(key, () => store.addComment(mine.anchor, text.trim()));
    if (!result) return;
    if (!result.ok) {
      const why = result.message ?? "The comment could not be saved.";
      setSaveError(why);
      // Where the composer was closed meanwhile, this is the only word of it.
      if (latest.current.composing !== mine) setAnnounce(`Comment not saved. ${why}`);
      return;
    }
    // Only what was saved is cleared and closed: by now another comment may be under way.
    if (kept.get(key) === text) keep(key, "");
    if (latest.current.composing === mine) closeComposer(false);
    const immediate = state?.project.sendMode === "immediate";
    setAnnounce(!immediate ? "Comment saved as a draft" : result.thread && isDraft(result.thread) ? "Comment saved as a draft; it could not be sent" : result.thread?.delivery === "queued" ? "Comment queued" : "Comment sent");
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
    if (!commentableBoard(key)) return;
    setHover(null);
    setPicking({ key, hit: null });
    setAnnounce("Whole board. Arrow down for its elements, Enter to comment.");
  };
  /** A click on a board's title comments on the whole board. */
  const placeBoard = (key: string) => { ticket.current++; select(key); if (commentableBoard(key)) compose({ key, hit: null }, { x: 0, y: 0 }, true); };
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
  /** The open thread stays where it was opened, whatever becomes of it, so nothing moves under the person's hands. */
  const [heldGroup, setHeldGroup] = useState<GroupId | null>(null);
  const openThread = (id: string | null) => {
    setOpenId(id);
    const t = threads.find(x => x.id === id);
    setHeldGroup(t ? groupOf(t) : null);
    if (!t) return;
    if (filter !== "all" && (t.state === "resolved") !== (filter === "resolved")) setFilter("all");
    const key = boardFor(t, boards)?.key;
    if (key) select(key);
    showPanel();
  };
  const changed = (t: Numbered) => elementChanged(t, geometry[boardFor(t, boards)?.key ?? ""] ?? NO_GEOMETRY);
  const retexted = (t: Numbered) => textChanged(t, geometry[boardFor(t, boards)?.key ?? ""] ?? NO_GEOMETRY);
  const raised = (v: string): boolean => !!app.snapshot?.attention?.some(i => i.id === `canvas_delivery:${projectId}/${v}`);
  const reasonFor = (v: string): string => reasons[v] && reasons[v] !== STARTING ? reasons[v] : raised(v) ? "pacer keeps trying." : "They wait until an agent picks them up.";
  const starting = (v: string, since: number): boolean => {
    const who = listener(attachments, v)?.participant ?? v;
    return isStarting(app.snapshot?.tasks.find(t => `task:${t.id}` === who)?.state, reasons[v], now / 1000 - since, raised(v));
  };
  const authorOf = (task: string): string | undefined => boards.find(b => b.view === `task:${task}`)?.author ?? app.snapshot?.tasks.find(t => t.id === task)?.executor ?? undefined;

  // What happens to sent comments by itself, read aloud. The person's own writes say so where they are made.
  const before = useRef(new Map<string, Numbered>());
  useEffect(() => {
    const news = threads.flatMap(t => {
      const was = before.current.get(t.id), reply = t.comments.slice(was?.comments.length).findLast(m => m.author !== "human");
      return !was ? [] : [
        ...(reply ? [`${agentName(reply.author, authorOf)} replied to comment ${t.n}`] : []),
        ...(t.delivery !== was.delivery && was.delivery !== "draft" && NEWS[t.delivery] ? [`Comment ${t.n} ${NEWS[t.delivery]}`] : []),
      ];
    });
    before.current = new Map(threads.map(t => [t.id, t]));
    if (news.length) setAnnounce(news.length > 3 ? `${news.slice(0, 3).join(". ")}. ${news.length - 3} more changes` : news.join(". "));
  }, [threads]);

  // Another project: nothing of this one stays open.
  useEffect(() => { setOpenId(null); setComposing(null); setPicking(null); setHover(null); setGeometry({}); gone.current.clear(); setAway(new Set()); setSaveError(null); ticket.current++; }, [projectId]);

  const composedBoard = composing && boards.find(b => b.key === composing.key);
  return {
    enabled, store, threads, threadsError, attachments, refused, projectId, sendMode: state?.project.sendMode ?? "batch", now, announce, say: setAnnounce, once, busy, saveError, away, bringBack, returns, writing, heldGroup,
    on, setMode, filter, setFilter, openId, openThread, byBoard, geometry, changed, retexted, reasonFor, starting, authorOf, stepOver: (task: string) => stepsOver.includes(task), plan: sendPlan(threads, attachments),
    composing, composedBoard, closeComposer, save, place, placeBoard, point, unpoint: () => setHover(null), enter, endPick, onKey, reveal, attach, highlight,
    /** What is outlined on its board: the element, or the whole board; a bare point has only its pin. */
    outline: composing ? (composing.hit || composing.whole ? composing : null) : picking ?? hover,
    /** Where the composer belongs, in the stage's pixels. */
    composePoint: composing && composedBoard ? { x: view.x + (composedBoard.x + composing.point.x - scrollOf(composing.key).x) * view.k, y: view.y + (composedBoard.y + composing.point.y - scrollOf(composing.key).y) * view.k } : null,
  };
}
