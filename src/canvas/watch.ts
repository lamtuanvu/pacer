// The canvas file watcher: fs.watch on every view root, a per-project trailing
// debounce, and a 5-second poll for volumes where watch events are unreliable. Every
// event comes from a scan result (scanEvents), whoever asked for the scan, and is published by
// publishScan, which computes the diff under the outbox lock (ruling R21).
import { watch, type FSWatcher } from "node:fs";
import { publish as publishOutbox } from "../link/publish";
import type { Ctx } from "../types";
import { publishScan, scanEvents, type CanvasEvent } from "./scan";
import { canvasInUse, listProjects, listViews } from "./store";

export const SCAN_DEBOUNCE_MS = 150;
export const SCAN_POLL_MS = 5000;
/** A project that keeps changing is still scanned at least this often. */
const SCAN_MAX_WAIT_MS = 1000;

export type { CanvasEvent };
export { scanEvents };

export interface CanvasWatcher { stop(): void; poke(projectId: string): void }

const live = new Set<{ timers(): number; handles(): number }>();
/** Diagnostics: timers and fs.watch handles held by running watchers. */
export function activeCanvasWatchResources(): { timers: number; handles: number } {
  let timers = 0, handles = 0;
  for (const w of live) { timers += w.timers(); handles += w.handles(); }
  return { timers, handles };
}

let registered: { pacerHome: string; watcher: CanvasWatcher } | null = null;

/**
 * Who wants to know a project's boards changed: the thread that runs checks (check-schedule.ts). The watcher may run in
 * the background worker, where there is no plugin host, so it only says "changed" (`onChanged` of the watcher, which the
 * worker forwards to the service) and never checks anything itself.
 */
type ChangeListener = (ctx: Ctx, projectId: string) => void;
const listeners = new Set<ChangeListener>();
export function onCanvasChanged(listener: ChangeListener): () => void {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}
const notify = (ctx: Ctx, projectId: string) => { for (const l of listeners) { try { l(ctx, projectId); } catch { /* a listener must not stop a scan */ } } };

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
  // An unknown or unreadable project has nothing to publish; a failed publish marks the
  // project, so the next scan re-emits the change. The caller's write already succeeded.
  await publishScan(ctx, projectId, e => publishOutbox(ctx, e), undefined, id => notify(ctx, id));
}

/**
 * `publish` receives a function returning the events; call it under the outbox lock
 * (`publish(ctx, events)` from link/publish does). It may return a promise. Throwing,
 * rejecting, returning false, or returning a publish report with errors counts as a failed
 * delivery: the change is re-emitted by the next scan of that project (at the latest the
 * next poll).
 */
export function startCanvasWatcher(ctx: () => Ctx, publish: (events: () => CanvasEvent[]) => unknown, onChanged?: (projectId: string) => void): CanvasWatcher {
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
    // A home that never used the canvas has nothing to watch, and listing projects would create the canvas tables.
    for (const p of canvasInUse(c) ? listProjects(c) : []) {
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

  const scan = (projectId: string, c: Ctx = ctx()) => {
    if (stopped) return;
    // A closed or removed project has nothing to publish.
    void publishScan(c, projectId, events => (stopped ? true : publish(events)), undefined, id => { notify(c, id); onChanged?.(id); });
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
    let c: Ctx;
    let ids: string[];
    try {
      c = ctx();
      ids = !canvasInUse(c) ? [] : listProjects(c).map(p => p.id);
    } catch { return; }
    for (const id of ids) if (!pending.has(id)) scan(id, c);
    // Once per tick, after the scans have refreshed the views.
    try { syncWatches(c); } catch { /* retried next tick */ }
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
