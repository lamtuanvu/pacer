// Decides when boards are checked (check.ts does the checking). Runs in the service's main thread. The background
// worker's watcher says that a project changed (a message the service forwards to `poke`); this also looks at every
// open project now and then, so a missed message, a restart, a plugin that was just enabled or an edit made while
// the service was down all end in a check. Projects wait in a set and are worked one at a time, so a project that
// changes all the time is checked once per pass, not once per change.
import type { Ctx } from "../types";
import { projectCheckers, checkSignature, runChecks, dropFindings, unrenderedBoards } from "./check";
import { checkRecords, setChecksApply, storedBoards } from "./findings";
import { connectedPages } from "./report";
import { keyer } from "./report-key";
import { projectState } from "./scan";
import { canvasDatabase, canvasInUse, getProject, listProjects } from "./store";
import { onCanvasChanged } from "./watch";

export const CHECK_DEBOUNCE_MS = 400;
export const CHECK_POLL_MS = 5000;
/** A project that keeps changing is still checked at least this often. */
const CHECK_MAX_WAIT_MS = 3000;

export interface CheckScheduler {
  poke(projectId: string): void;
  stop(): void;
  /** Resolves when nothing is waiting or running (tests, and shutdown). */
  settled(): Promise<void>;
}

/** Whether findings or records of an earlier check are stored (overrides stay and are not a reason to look). */
const hasCheckState = (ctx: Ctx, projectId: string): boolean => {
  const db = canvasDatabase(ctx);
  return ["canvas_findings", "canvas_checks"].some(t => db.query(`SELECT 1 FROM ${t} WHERE project_id = ? LIMIT 1`).get(projectId) !== null);
};

/**
 * Boards that were checked while no page could render them are checked again while a page that shows the project is
 * connected, at most once per content every `RETRY_MIN_S`. A retry that fails too (the page was busy, reloading after the
 * edit, or slow) is tried again later, so the board never stays unverified until someone checks by hand. Each failed
 * retry doubles the wait, up to `RETRY_MAX_S`, so a page that can never render this board does not cost a full check
 * of it every minute. A page that arrives (another one alongside, or one after the canvas had none for `RETRY_MIN_S`)
 * may be one that renders: the doubling starts over, so it is tried within `RETRY_MIN_S`. A tab that drops and enrols
 * again within that time is no new page, and never makes a retry sooner than `RETRY_MIN_S` after the last.
 */
/** When a content was last retried and how often, kept across connections, so a tab that keeps dropping and enrolling again cannot make a recheck more often than the wait. */
export const RETRY_MIN_S = 60, RETRY_MAX_S = 15 * 60;
const retriedAt = new Map<string, { at: number; n: number }>();
/** The wait after `n` retries of one content. */
export const retryWait = (n: number): number => Math.min(RETRY_MAX_S, RETRY_MIN_S * 2 ** Math.max(0, n - 1));
const retriedKey = (ctx: Ctx, projectId: string) => `${ctx.pacerHome}\0${projectId}`;
/** Per project: the pages seen at the last pass, and since when it has had none. */
const pagesSeen = new Map<string, { pages: number; noneSince: number | null; at: number }>();
/** How many projects are remembered (tests). */
export const pagesSeenCount = (): number => pagesSeen.size;
/** Starts the doubling over for a project's contents when a page arrived since the last pass. */
function noticeArrival(ctx: Ctx, projectId: string, pages: number, now: number): void {
  const key = retriedKey(ctx, projectId), seen = pagesSeen.get(key) ?? { pages: 0, noneSince: null };
  const arrived = pages > seen.pages && (seen.pages > 0 || seen.noneSince === null || now - seen.noneSince >= RETRY_MIN_S);
  if (arrived) for (const [stamp, r] of retriedAt) if (stamp.startsWith(`${key}\0`)) r.n = 0;
  // A project nobody has looked at for longer than the longest wait (closed, removed, another home) is forgotten, so the map cannot grow without bound.
  for (const [k, v] of pagesSeen) if (k !== key && now - v.at >= RETRY_MAX_S) pagesSeen.delete(k);
  pagesSeen.set(key, { at: now, pages, noneSince: pages > 0 ? null : seen.pages > 0 || seen.noneSince === null ? now : seen.noneSince });
}
const nowS = (ctx: Ctx): number => (ctx.clock ?? (() => Math.floor(Date.now() / 1000)))();

/** Checks the boards of one project that were not checked for their current content and the current plugins. One scan serves the whole pass. */
export async function checkProject(ctx: Ctx, projectId: string, stopped: () => boolean = () => false): Promise<number> {
  const project = getProject(ctx, projectId);
  if (!project?.token) return 0;
  const checkers = projectCheckers(ctx, projectId);
  if (!checkers.length) {
    // Nothing checks this project: what plugins found earlier goes, records included (a person's overrides stay: they hold again for the same content), so no board waits for a check that
    // will not come (a plugin was disabled, removed or refused). The remembered kinds stay: the plugin back checks again.
    setChecksApply(ctx, projectId, false);
    if (hasCheckState(ctx, projectId)) await dropFindings(ctx, projectId, undefined, undefined, { keepOverrides: true });
    return 0;
  }
  setChecksApply(ctx, projectId, true);
  const state = projectState(ctx, projectId), signature = checkSignature(checkers);
  const keyOf = keyer(ctx, projectId, v => state.views.find(x => x.view === v)?.root);
  const records = checkRecords(ctx, projectId);
  const present = new Set(state.boards.map(b => `${b.view}/${b.id}`));
  // A board that is gone from a view takes what was stored for it in that view along, and nothing in another view.
  for (const f of storedBoards(ctx, projectId).filter(f => !present.has(`${f.view}/${f.board}`))) await dropFindings(ctx, projectId, f.board, f.view);
  const unrendered = unrenderedBoards(ctx, projectId), pages = connectedPages(ctx, projectId);
  noticeArrival(ctx, projectId, pages, nowS(ctx));
  let ran = 0;
  for (const board of state.boards) {
    if (stopped()) break;
    if (board.hash === null) continue;
    let key: string;
    try { key = keyOf(board.view, board.file, board.hash); } catch { continue; }
    const record = records.get(JSON.stringify([board.view, board.id]));
    if (record?.key === key && record.signature === signature) {
      const stamp = `${retriedKey(ctx, projectId)}\0${key}`, now = nowS(ctx);
      const last = retriedAt.get(stamp);
      const again = pages > 0 && unrendered.has(JSON.stringify([board.view, board.id])) && (!last || now - last.at >= retryWait(last.n));
      if (!again) continue;
      if (retriedAt.size > 256) for (const [k, r] of retriedAt) if (now - r.at >= RETRY_MAX_S) retriedAt.delete(k);
      retriedAt.set(stamp, { at: now, n: (last?.n ?? 0) + 1 });
    }
    try { await runChecks(ctx, projectId, board.id, board.view); ran++; } catch { /* a board that cannot be read has no findings to make */ }
  }
  return ran;
}

/**
 * Starts checking boards in this thread. `getCtx` gives a current context each time; nothing runs until a project
 * changes or the poll comes round, and with no check plugin enabled each pass is one registry look and a query.
 */
export function startCanvasChecks(getCtx: () => Ctx, opts: { debounceMs?: number; pollMs?: number } = {}): CheckScheduler {
  const debounceMs = opts.debounceMs ?? CHECK_DEBOUNCE_MS, pollMs = opts.pollMs ?? CHECK_POLL_MS;
  let stopped = false, draining: Promise<void> | null = null;
  const queue = new Set<string>(), timers = new Map<string, { timer: ReturnType<typeof setTimeout>; since: number }>();

  const drain = (): void => {
    if (draining || stopped) return;
    draining = (async () => {
      try {
        while (!stopped && queue.size) {
          const id = queue.values().next().value as string;
          queue.delete(id);
          try { await checkProject(getCtx(), id, () => stopped); } catch { /* the next change or poll tries again */ }
        }
      } finally {
        draining = null;
      }
    })();
  };

  const poke = (projectId: string): void => {
    if (stopped) return;
    const now = Date.now(), cur = timers.get(projectId);
    if (cur) clearTimeout(cur.timer);
    const since = cur?.since ?? now;
    const delay = Math.max(0, Math.min(debounceMs, since + CHECK_MAX_WAIT_MS - now));
    timers.set(projectId, { since, timer: setTimeout(() => { timers.delete(projectId); queue.add(projectId); drain(); }, delay) });
  };

  const poll = setInterval(() => {
    if (stopped) return;
    try { const ctx = getCtx(); if (canvasInUse(ctx)) for (const p of listProjects(ctx)) if (!timers.has(p.id)) poke(p.id); } catch { /* retried next time */ }
  }, pollMs);
  const first = setTimeout(() => { try { const ctx = getCtx(); if (canvasInUse(ctx)) for (const p of listProjects(ctx)) poke(p.id); } catch { /* the poll tries again */ } }, 0);
  const off = onCanvasChanged((_ctx, projectId) => poke(projectId));

  return {
    poke,
    stop() {
      if (stopped) return;
      stopped = true;
      clearInterval(poll); clearTimeout(first); off();
      for (const { timer } of timers.values()) clearTimeout(timer);
      timers.clear(); queue.clear();
    },
    settled() {
      const idle = () => stopped || (!draining && !queue.size && !timers.size);
      if (idle()) return Promise.resolve();
      return new Promise<void>(resolve => {
        const tick = setInterval(() => { if (idle()) { clearInterval(tick); resolve(); } }, 10);
      });
    },
  };
}
