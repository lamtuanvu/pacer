// The canvas file watcher: fs.watch on every view root, a per-project trailing
// debounce, and a 5-second poll for volumes where watch events are unreliable. Every
// event comes from a scan result (scanEvents), whoever asked for the scan.
import { watch, type FSWatcher } from "node:fs";
import { publish as publishOutbox } from "../link/publish";
import type { Ctx } from "../types";
import { boardKey, scanProject, type ScanResult } from "./scan";
import { listProjects, listViews } from "./store";

export const SCAN_DEBOUNCE_MS = 150;
export const SCAN_POLL_MS = 5000;
/** A project that keeps changing is still scanned at least this often. */
const SCAN_MAX_WAIT_MS = 1000;

export type CanvasEvent = {
  type: "entity";
  data: { kind: "canvas_project" | "canvas_board"; id: string; value?: unknown; removed?: true };
};

export interface CanvasWatcher { stop(): void; poke(projectId: string): void }

/** Entity events for one scan: the project when project-level state changed, and
 *  each added, changed or removed board (id `<project>/<view>/<board>`). */
export function scanEvents(result: ScanResult): CanvasEvent[] {
  const { state, changed } = result;
  const { project } = state;
  const events: CanvasEvent[] = [];
  if (changed.index) {
    events.push({ type: "entity", data: { kind: "canvas_project", id: project.id, value: {
      id: project.id, name: project.name, root: project.root, rev: project.rev, index_error: project.indexError,
      boards: state.boards.filter(b => !b.incoming).length, views: state.views,
    } } });
  }
  const byKey = new Map(state.boards.map(b => [boardKey(b), b]));
  for (const key of changed.boards) {
    const id = `${project.id}/${key}`;
    const board = byKey.get(key);
    events.push(board
      ? { type: "entity", data: { kind: "canvas_board", id, value: { projectId: project.id, ...board } } }
      : { type: "entity", data: { kind: "canvas_board", id, removed: true } });
  }
  return events;
}

const live = new Set<{ timers(): number; handles(): number }>();
/** Diagnostics: timers and fs.watch handles held by running watchers. */
export function activeCanvasWatchResources(): { timers: number; handles: number } {
  let timers = 0, handles = 0;
  for (const w of live) { timers += w.timers(); handles += w.handles(); }
  return { timers, handles };
}

let registered: { pacerHome: string; watcher: CanvasWatcher } | null = null;

/**
 * Asks for a scan of one project after a change. A watcher running in this thread
 * for the same data home takes the poke (debounced); otherwise the project is
 * scanned now and its events are published to the event stream. Never rejects.
 */
export async function pokeCanvas(ctx: Ctx, projectId: string): Promise<void> {
  if (registered && registered.pacerHome === ctx.pacerHome) {
    registered.watcher.poke(projectId);
    return;
  }
  let events: CanvasEvent[];
  try {
    events = scanEvents(scanProject(ctx, projectId));
  } catch {
    return; // An unknown or unreadable project has nothing to publish; the caller's write already succeeded.
  }
  if (events.length) await publishOutbox(ctx, events);
}

export function startCanvasWatcher(ctx: () => Ctx, publish: (events: CanvasEvent[]) => void): CanvasWatcher {
  let stopped = false;
  const pending = new Map<string, { timer: ReturnType<typeof setTimeout>; since: number }>();
  const watches = new Map<string, { handle: FSWatcher; projects: Set<string> }>();
  let initial: ReturnType<typeof setTimeout> | null = null;
  let poll: ReturnType<typeof setInterval> | null = null;

  const closeWatch = (root: string) => {
    const w = watches.get(root);
    if (!w) return;
    watches.delete(root);
    try { w.handle.close(); } catch { /* already closed */ }
  };

  /** Brings the fs.watch set in line with the open projects and their view roots. */
  const syncWatches = (c: Ctx) => {
    const wanted = new Map<string, Set<string>>();
    for (const p of listProjects(c)) {
      const roots = new Set([p.root, ...listViews(c, p.id).filter(v => v.state === "ok").map(v => v.root)]);
      for (const root of roots) {
        if (!wanted.has(root)) wanted.set(root, new Set());
        wanted.get(root)!.add(p.id);
      }
    }
    for (const root of [...watches.keys()]) if (!wanted.has(root)) closeWatch(root);
    for (const [root, projects] of wanted) {
      const have = watches.get(root);
      if (have) { have.projects = projects; continue; }
      let handle: FSWatcher;
      try {
        handle = watch(root, { recursive: true, persistent: false }, () => {
          const w = watches.get(root);
          if (w) for (const id of w.projects) poke(id);
        });
      } catch {
        continue; // Missing or unwatchable root: the poll covers it and retries next tick.
      }
      handle.on("error", () => closeWatch(root));
      watches.set(root, { handle, projects });
    }
  };

  const scan = (projectId: string) => {
    if (stopped) return;
    let events: CanvasEvent[] = [];
    const c = ctx();
    try {
      events = scanEvents(scanProject(c, projectId));
    } catch { /* closed or removed project: nothing to publish */ }
    if (events.length && !stopped) publish(events);
    try { syncWatches(c); } catch { /* retried by the poll */ }
  };

  const poke = (projectId: string) => {
    if (stopped) return;
    const now = Date.now();
    const cur = pending.get(projectId);
    if (cur) clearTimeout(cur.timer);
    const since = cur?.since ?? now;
    const delay = Math.max(0, Math.min(SCAN_DEBOUNCE_MS, since + SCAN_MAX_WAIT_MS - now));
    const timer = setTimeout(() => { pending.delete(projectId); scan(projectId); }, delay);
    pending.set(projectId, { timer, since });
  };

  const tick = () => {
    if (stopped) return;
    let ids: string[] = [];
    try {
      const c = ctx();
      syncWatches(c);
      ids = listProjects(c).map(p => p.id);
    } catch { return; }
    for (const id of ids) if (!pending.has(id)) scan(id);
  };

  const resources = {
    timers: () => pending.size + (initial ? 1 : 0) + (poll ? 1 : 0),
    handles: () => watches.size,
  };
  live.add(resources);

  const watcher: CanvasWatcher = {
    poke,
    stop() {
      if (stopped) return;
      stopped = true;
      if (initial) clearTimeout(initial);
      initial = null;
      if (poll) clearInterval(poll);
      poll = null;
      for (const { timer } of pending.values()) clearTimeout(timer);
      pending.clear();
      for (const root of [...watches.keys()]) closeWatch(root);
      live.delete(resources);
      if (registered?.watcher === watcher) registered = null;
    },
  };

  initial = setTimeout(() => { initial = null; tick(); }, 0);
  poll = setInterval(tick, SCAN_POLL_MS);
  try { registered = { pacerHome: ctx().pacerHome, watcher }; } catch { /* no context yet: pokes scan directly */ }
  return watcher;
}
