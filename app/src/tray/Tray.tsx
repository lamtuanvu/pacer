import { useDialogs } from "../ds/useDialogs";
import { afterAction, afterVerdict, keepFocus } from "../data/announce";
import { freshRunAction } from "../../../src/view-model/run-action";
import { OutcomeError, outcomeProblem, shortActionLabel, UNCHANGED_WORDS } from "../../../src/view-model/run-gate";
import { DensityProvider } from "../ds/Density";
import { ListRow, ListRowLink, Skeleton } from "../ds/Patterns";
import { SectionHeading } from "../ds/SectionHeading";
import { Button, ButtonLink, IconButton, TextAction } from "../ds/Button";
import type { ActivityEntry } from "../../../src/activity/log";
import type { JSX } from "preact";
import { useLayoutEffect, useRef, useState } from "preact/hooks";
import type { ClientSnapshot } from "../../../src/view-model/snapshot";
import type { BrowserApi } from "../data/api";
import type { Action, AttentionItem } from "../../../src/attention/types";
import { agentInfo, markAgent, runnerAgent } from "../../../src/view-model/agents";
import { backIn, clock, durationWords } from "../../../src/view-model/time";
import { attentionStatus, paceStatus, taskStatus } from "../../../src/view-model/words";
import { usageView, captionReset } from "../../../src/view-model/usage";
import { plannerMeter } from "../../../src/view-model/selectors";
import { AgentMark } from "../ds/AgentMark";
import { UsageMeter } from "../ds/UsageMeter";
import { Pill } from "../ds/Pill";
import { StatusGlyph } from "../ds/StatusGlyph";
import { executorPace, executorEligibility, machineWaitWords } from "../../../src/view-model/capacity";
import { Icon, type IconName } from "../ds/icons";
import type { Status } from "../../../src/view-model/words";
import { Switch } from "../ds/Controls";
import { Kbd } from "../ds/Kbd";
import { appHref, type TrayIpc } from "./ipc";
import { actionError, actionRoute, actionSupported, visibleFailure, executorUsage, executorValue, offExecutorLabel, primaryAction, shortTitle, trayModel, trayUpdate, type TrayAppUpdate } from "./model";
import { windowWords, resetWords } from "../../../src/view-model/usage";

export interface TrayProps { snapshot: ClientSnapshot | null; api: BrowserApi; ipc: TrayIpc; connected?: boolean; sessionEnded?: boolean; activity?: ActivityEntry[]; ops?: ReadonlySet<string>;
  /** Fetches the snapshot until the row an action was taken on has left it. */
  onRefresh?: (item: { id: string; since: number }) => void;
  /** How long an accepted row stays Done before its button works again. */
  settleMs?: number;
  /** The app's own update state (ADR 0034). */
  appUpdate?: TrayAppUpdate }
/** One short verb per row, as on the board; the full label stays in the tooltip. */
export function rowLabel(label: string): string {
  const short = shortActionLabel(label);
  if (short) return short;
  // "Open planner settings" and the like: the row title already says what; the button says where.
  if (/^open\b.*\bsettings$/i.test(label)) return "Settings";
  // "Retry on Codex" names where the retry goes; other long labels ("Review changes") keep their verb only.
  if (/^retry on \S/i.test(label) || label.length <= 12) return label;
  return label.trim().split(/\s+/)[0] ?? label;
}

/** Preserve the shared status vocabulary while using strokes for transport controls. */
function TrayStatusGlyph({ status }: { status: Status }) {
  const icon = ({ "\u25b6": "play", "\u23f8": "pause", "\u22ef": "more", "\u23f3": "time" } as Record<string, IconName>)[status.glyph];
  return icon ? <span className={`pc-status--${status.tone}`} aria-hidden="true"><Icon name={icon} /></span> : <StatusGlyph status={status} />;
}

/** How long a row stays done while its snapshot catches up. */
const SETTLE_MS = 10_000;
/** `item` is the attention item offering the action: a run action reads that offer again first. */
export async function performAction(action: Action, api: BrowserApi, ipc: TrayIpc, ops: ReadonlySet<string> = new Set(), item?: AttentionItem) {
  if (!actionSupported(action, ops)) throw new Error("This service does not support this action");
  if ((action.op === "task.answer" || action.op === "dispatch.answer") && typeof action.params.text !== "string") await ipc.open(`/needs-you?answer=${encodeURIComponent(String(action.params.id))}`);
  else if (action.op === "ui.open") await ipc.open(actionRoute(action));
  else {
    const offered = item ? await freshRunAction(item, action, (op, params) => api.call(op, params)) : action;
    const problem = outcomeProblem(action.op, await api.call(offered.op, offered.params));
    if (problem) throw new OutcomeError(problem);
  }
}
/** Native Tab order is also the arrow-key order, including expanded strategies. */
export function moveFocus(root: HTMLElement, key: string): boolean {
  if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(key)) return false;
  const rows = [...root.querySelectorAll<HTMLElement>("a[href],button:not(:disabled),input:not(:disabled)")];
  const visibleRows = rows.filter(row => !row.hidden);
  rows.splice(0, rows.length, ...visibleRows);
  if (!rows.length) return false;
  const at = rows.indexOf(root.ownerDocument.activeElement as HTMLElement);
  const index = at === -1 && key === "ArrowUp" ? rows.length - 1 : key === "Home" ? 0 : key === "End" ? rows.length - 1 : (at + (key === "ArrowDown" ? 1 : -1) + rows.length) % rows.length;
  rows[index]!.focus();
  return true;
}
/** Close in-app menus even when native hide is a no-op in browser preview. */
export async function dismissTray(closeMenus: () => void, hide: () => Promise<unknown>, report: (message: string) => void) {
  closeMenus();
  try { await hide(); }
  catch (error) { report(error instanceof Error ? error.message : "Could not hide tray"); }
}
export function Tray({ snapshot, api, ipc, connected = true, sessionEnded = false, activity = [], ops = new Set(), onRefresh, settleMs = SETTLE_MS, appUpdate = null }: TrayProps) {
  const root = useRef<HTMLDivElement>(null);
  const menu = useRef<HTMLElement>(null);
  const moreButton = useRef<HTMLButtonElement>(null);
  const [menuOpen, setMenuOpen] = useState(false);
  const [strategiesOpen, setStrategiesOpen] = useState(false);
  const [login, setLogin] = useState<boolean | null>(null);
  const strip = useRef<HTMLElement>(null);
  const model = snapshot && trayModel(snapshot, activity, appUpdate);
  // The app's own update does not need the service (ADR 0034): with no snapshot the row still shows,
  // and opens the window, whose page offers the update while the service is down.
  const update = model ? model.update : trayUpdate(undefined, appUpdate);
  // Read by a settling row's timer, which outlives the render that started it.
  const rows = useRef(snapshot?.attention);
  rows.current = snapshot?.attention;
  // The acted row's button: focus lost when it leaves goes to the popover at once, before it is painted on the body.
  const acted = useRef<HTMLElement | null>(null);
  useLayoutEffect(() => {
    const control = acted.current;
    if (!control || control.isConnected) return;
    acted.current = null;
    keepFocus(control.ownerDocument);
  });
  const stripData = JSON.stringify(model?.executors);
  // A failure on a Needs you row belongs to that row: it clears once the row is gone.
  const [failure, setFailure] = useState<{ message: string; item?: string } | null>(null);
  const setError = (message: string) => setFailure(message ? { message } : null);
  const dialogs = useDialogs();
  // Rows whose action the service accepted: done, and gone with the next snapshot.
  const [settled, setSettled] = useState<ReadonlySet<string>>(new Set());
  const [busy, setBusy] = useState(false), [busyItem, setBusyItem] = useState<string>(), inFlight = useRef(false), mounted = useRef(true);
  useLayoutEffect(() => () => { mounted.current = false; }, []);
  const act = (work: () => Promise<unknown>, item?: string) => {
    if (inFlight.current) return;
    inFlight.current = true; setBusy(true); setBusyItem(item); setFailure(null);
    void work().catch(e => { if (mounted.current) setFailure({ message: actionError(e), item }); }).finally(() => { inFlight.current = false; if (mounted.current) { setBusy(false); setBusyItem(undefined); } });
  };
  useLayoutEffect(() => {
    const measure = () => {
      if (!root.current) return;
      const popup = menu.current;
      const popupStyle = popup && getComputedStyle(popup);
      const needed = popup && popupStyle
        ? Math.min(popup.scrollHeight + parseFloat(popupStyle.borderTopWidth) + parseFloat(popupStyle.borderBottomWidth), parseFloat(popupStyle.getPropertyValue("--size-340"))) + parseFloat(popupStyle.bottom)
        : 0;
      // Main content does not stretch with the open menu, so resize can shrink too.
      const main = root.current.querySelector<HTMLElement>(".tray-main")!;
      const footer = root.current.querySelector<HTMLElement>(".tray-actions")!;
      const height = main.scrollHeight + footer.getBoundingClientRect().height;
      // The window is the body's border box: add its border around the tray.
      const body = getComputedStyle(root.current.ownerDocument.body);
      const frame = parseFloat(body.borderTopWidth) + parseFloat(body.borderBottomWidth);
      void ipc.resize(Math.min(560, Math.max(height, needed) + frame)).catch(() => {});
    };
    measure();
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(measure);
    if (root.current) {
      observer?.observe(root.current);
      observer?.observe(root.current.querySelector(".tray-main")!);
    }
    if (menu.current) observer?.observe(menu.current);
    return () => observer?.disconnect();
  });
  useLayoutEffect(() => {
    if (!menuOpen) return;
    menu.current?.querySelector<HTMLElement>("button:not(:disabled),a[href]")?.focus();
    const outside = (event: PointerEvent) => {
      if (!menu.current?.contains(event.target as Node) && !moreButton.current?.contains(event.target as Node)) {
        setMenuOpen(false); setStrategiesOpen(false);
      }
    };
    document.addEventListener("pointerdown", outside);
    return () => document.removeEventListener("pointerdown", outside);
  }, [menuOpen]);
  useLayoutEffect(() => {
    if (!menuOpen || !ipc.desktop) return;
    let current = true;
    setLogin(null);
    void ipc.loginItem().then(value => { if (current) setLogin(value); }).catch(e => { if (current) setError(e instanceof Error ? e.message : "Could not read login item"); });
    return () => { current = false; };
  }, [menuOpen, ipc.desktop]);
  useLayoutEffect(() => {
    const element = strip.current;
    if (!element) return;
    const measure = () => {
      const items = [...element.querySelectorAll<HTMLElement>("[data-executor]")];
      const overflow = element.querySelector<HTMLElement>("[data-overflow]")!;
      items.forEach(item => { item.hidden = false; });
      overflow.hidden = false;
      overflow.textContent = `+${items.length}`;
      const style = getComputedStyle(element), gap = parseFloat(style.columnGap);
      const fixed = [...element.children].filter(child => !child.hasAttribute("data-executor") && !child.hasAttribute("data-overflow") && !child.classList.contains("tray-grow"));
      const available = element.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight) - fixed.reduce((sum, child) => sum + child.getBoundingClientRect().width + gap, 0);
      const widths = items.map(item => item.getBoundingClientRect().width + gap);
      let remaining = available;
      let count = items.length;
      if (widths.reduce((sum, width) => sum + width, 0) > available) {
        count = 0;
        for (const [index, width] of widths.entries()) {
          const hidden = items.length - index - 1;
          overflow.textContent = `+${hidden}`;
          const reserve = hidden > 0 ? overflow.getBoundingClientRect().width + gap : 0;
          if (width + reserve > remaining) break;
          remaining -= width;
          count++;
        }
      }
      items.forEach((item, index) => { item.hidden = index >= count; });
      overflow.hidden = count === items.length;
      overflow.textContent = `+${items.length - count}`;
      overflow.title = items.slice(count).map(item => item.title).join("\n");
    };
    measure();
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(measure);
    observer?.observe(element);
    return () => observer?.disconnect();
  }, [stripData]);
  const navigate = (route: string) => (event: JSX.TargetedMouseEvent<HTMLAnchorElement>) => { event.preventDefault(); act(() => ipc.open(route)); };
  const updateRow = update && <TextAction className="tray-waiting" href={appHref(update.route)} onClick={navigate(update.route)}><TrayStatusGlyph status={update}/><span className="tray-grow">{update.label}</span><span className="tray-chevron"><Icon name="chevron-right" /></span></TextAction>;
  // An action that asks first runs only after the person confirms it; the dialog starts on Cancel.
  const perform = (action: Action, row: AttentionItem) => {
    const item = row.id, key = `${row.id}:${row.since}`;
    // A row action's button, to keep focus on the popover if it leaves with the row.
    const control = root.current?.ownerDocument.activeElement as HTMLElement | null | undefined;
    const run = () => act(async () => {
      await performAction(action, api, ipc, ops, row);
      if (!/^(step|run|question)\./.test(action.op)) { afterVerdict(action); return; }
      // The service publishes a run's rows late: fetch them now, and hold this one meanwhile.
      setSettled(held => new Set(held).add(key));
      // Announce only: when the acted row leaves, focus the popover — never another row's action.
      afterAction(action);
      acted.current = control ?? null;
      if (control) {
        const doc = control.ownerDocument;
        let checks = 0;
        const watch = setInterval(() => {
          if (!control.isConnected) {
            clearInterval(watch);
            keepFocus(doc);
          } else if (++checks >= 75) clearInterval(watch);
        }, 200);
      }
      onRefresh?.(row);
      setTimeout(() => {
        if (!mounted.current) return;
        setSettled(held => new Set([...held].filter(done => done !== key)));
        if (!rows.current?.some(other => other.id === row.id && other.since === row.since)) return;
        // role=alert on the visible line already announces; do not also speak via the live region.
        setFailure({ message: UNCHANGED_WORDS, item });
      }, settleMs);
    }, item);
    if (!action.confirm) { run(); return; }
    if (inFlight.current) return;
    void dialogs.confirm(action.confirm, action.label, shortActionLabel(action.label) ?? action.label).then(yes => { if (yes && mounted.current) run(); });
  };
  const onKeyDown = (event: KeyboardEvent) => {
    // An open confirmation owns the keyboard.
    if (dialogs.dialog) return;
    if (event.key === "Escape") { event.preventDefault(); void dismissTray(() => { setMenuOpen(false); setStrategiesOpen(false); if (menuOpen) moreButton.current?.focus(); }, menuOpen ? async () => {} : ipc.hide, setError); return; }
    if (event.metaKey || event.ctrlKey) {
      const action = ({ n: () => ipc.open("/tasks/new"), ",": () => ipc.open("/settings"), o: () => ipc.open("/"), ...(ipc.desktop ? { q: ipc.quit } : {}) } as Record<string, () => Promise<unknown>>)[event.key.toLowerCase()];
      if (action) { event.preventDefault(); act(action); }
      return;
    }
    if (root.current && moveFocus(menuOpen && menu.current ? menu.current : root.current, event.key)) event.preventDefault();
  };
  useLayoutEffect(() => {
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  });
  const planner = snapshot && plannerMeter(snapshot);
  const plannerView = planner ? usageView(planner.usageState, snapshot.at) : null;
  // A legacy service row carries only the raw meter fields; the record wins when present, and a record
  // without a figure is a state ("No usage figure"), never the row's old percent.
  const plannerMeterValue = planner?.usageState ? plannerView!.meter : plannerView?.meter ?? (planner?.usedPct != null ? Math.round(planner.usedPct) : null);
  const plannerWindow = plannerView?.window || windowWords(planner?.window);
  const plannerFigure = planner?.usageState ? plannerView!.figure
    : plannerView && plannerView.meter !== null ? plannerView.figure
    : planner?.usedPct != null ? `${Math.round(planner.usedPct)}%` : plannerView?.figure ?? "Usage unknown";
  const plannerReset = plannerView?.reset || (planner?.resetsAt != null ? resetWords(planner.resetsAt, snapshot!.at) : "");
  const pace = paceStatus(planner?.usageState?.verdict ?? planner?.verdict ?? "unknown");
  const tone = pace.tone;
  const offExecutors = model?.executors.filter(executor => executorValue(executor, snapshot!.at) === "off") ?? [];
  const mode = snapshot?.pause ? "Paused" : ({ normal: "Normal", relaxed: "Relaxed", strict: "Strict" } as Record<string, string>)[planner?.mode ?? snapshot?.mode?.mode ?? snapshot?.budget?.mode ?? "normal"] ?? "Normal";
  const pauseLabel = snapshot?.pause ? "Resume delegation" : "Pause delegation for 1 hour";
  const next = model?.queued[0];
  const nextExecutor = next?.executor ? agentInfo(runnerAgent(next.executor)).name : "executor";
  const machineWait = next?.queue ? machineWaitWords(next.queue)?.replace(/^Waiting: /, "") : undefined;
  const error = visibleFailure(failure, model?.attention);
  const timeOnly = (at: number) => clock(at, snapshot?.at ?? Date.now() / 1000);
  const waitingRow = model && model.waiting > 0 && !snapshot?.pause && <TextAction title={next ? shortTitle(next) : undefined} className="tray-waiting" href={appHref("/tasks")} onClick={navigate("/tasks")}><Icon name="time" /><span className="tray-grow tray-ellipsis">{machineWait ? `${model.waiting} waiting · ${machineWait}` : `${model.waiting} waiting for a free ${nextExecutor} slot`}{next ? ` · next: ${shortTitle(next)}` : ""}</span></TextAction>;
  return <DensityProvider value="compact"><span className="sr-only" role="status" aria-live="polite">{busy && busyItem ? "Working…" : ""}</span><div className={menuOpen ? "tray tray--menu-open" : "tray"} ref={root} aria-busy={busy}><main className="tray-main" aria-label="pacer tray">
    <section className="tray-planner" aria-label="Planner budget">
      <div className="tray-line">{planner && <AgentMark agent={planner.agent} size={18} labelled={false} />}<strong title={`${planner ? agentInfo(planner.agent).name : "pacer"} planner`}>{planner ? agentInfo(planner.agent).name : "pacer"}</strong><span className="tray-planner-label">planner</span><span className="tray-grow" /><Pill tone={pace.tone} title={pace.label}><StatusGlyph status={pace} /><span className="tray-pace-label">{pace.label}</span></Pill><span className="tray-mode" title={mode}><span className="tray-mode-label">{mode}</span></span></div>
      <UsageMeter used={plannerMeterValue} pace={planner?.pacePct ?? null} tone={tone} size="bar" label="Planner usage" text="none" stale={planner?.usageState?.freshness === "historical"} />
      <div className="tray-caption"><span>{plannerMeterValue !== null ? `${planner?.usageState ? plannerView!.summaryUsed : `${plannerFigure} of ${plannerWindow} used`} · pace ${planner?.pacePct != null ? Math.round(planner.pacePct) + "%" : "unknown"}` : plannerFigure}</span><span>{captionReset(plannerReset) ?? "reset unknown"}</span></div>
      {model && <div className="tray-policy">{model.policy}</div>}
    </section>
    {snapshot?.pause && <div className="tray-paused" role="status"><Icon name="pause" /><span className="tray-grow"><strong>Delegation paused</strong><span className="tray-reason">New work waits {snapshot.pause.until === null ? "until you resume" : `until ${timeOnly(snapshot.pause.until)}`}{!!model?.waiting && ` · ${model.waiting} ${model.waiting === 1 ? "task" : "tasks"} waiting`}</span></span><Button size="sm" busy={busy} disabled={sessionEnded} onClick={() => act(() => api.call("delegation.resume", {}))}>Resume</Button></div>}
    {!model && updateRow}
    {sessionEnded ? <p className="tray-notice" role="alert">Session ended. Run pacer open.</p> : !snapshot ? <Skeleton layout="rows" label="Connecting to pacer…" /> : !connected && <p className="tray-notice" role="status">Reconnecting…</p>}
    {model && <>
      <nav className="tray-counts" aria-label="Task counts">{[
        { n: model.needsCount, label: "needs you", route: "/needs-you", warn: true },
        { n: snapshot.counts?.running ?? model.active.length, label: "running", route: "/sessions" },
        { n: model.waiting, label: "waiting", route: "/tasks" },
        { n: model.done, label: "done today", route: "/tasks" },
      ].map(cell => <TextAction key={cell.label} className="tray-count" title={`${cell.n} ${cell.label}`} aria-label={`${cell.n} ${cell.label}`} href={appHref(cell.route)} onClick={navigate(cell.route)}><b className={!cell.n ? "tray-muted" : cell.warn ? "tray-idle" : undefined}>{cell.n}</b><span>{cell.label}</span></TextAction>)}</nav>
      {/* Update status sits above the fold: it can need action before the task lists. */}
      {updateRow}

      {model.attention.length ? <section className="tray-section" aria-label="Needs you"><div className="tray-section-heading"><SectionHeading className="tray-attention-heading">Needs you</SectionHeading><TextAction href={appHref("/needs-you")} onClick={navigate("/needs-you")}>All {model.needsCount} in Needs you</TextAction></div>
        {model.attention.slice(0, 3).map(item => {
          const proposed = primaryAction(item.actions);
          const action: Action | undefined = proposed && !actionSupported(proposed, ops) ? (item.taskId ? {label:"Open task",op:"ui.open",params:{view:"task",id:item.taskId}} : undefined) : proposed;
          const task = snapshot?.tasks.find(t => t.id === item.taskId);
          const status = attentionStatus(item, snapshot.tasks);
          const detail = item.detail?.trim();
          const taskTitle=<strong className="tray-ellipsis" title={shortTitle({ ...item, fullTitle: task?.fullTitle })}>{shortTitle({ ...item, fullTitle: task?.fullTitle })}</strong>;
          // Run items and gates use the shared status; ordinary task rows keep the board's waiting/failure glyphs.
          const runOrGate = !!item.gate || item.kind === "orchestrator_failed" || item.kind === "publish_hold";
          const tone = runOrGate ? (status.tone === "neutral" ? "info" : status.tone)
            : item.kind === "failed" ? "bad" : item.kind === "review" ? "info" : "warn";
          const glyph = runOrGate ? status.glyph
            : item.kind === "failed" ? "✕" : item.kind === "review" ? "●" : "◐";
          return <ListRow className={`tray-attention tray-attention--${item.kind}`} key={item.id}
            leading={<span className={`tray-attention-glyph tray-attention-glyph--${tone}`} title={status.label} aria-hidden="true">{glyph}</span>}
            content={<>{item.taskId?<TextAction className="tray-task-title" href={appHref(`/tasks/${encodeURIComponent(item.taskId)}`)} onClick={navigate(`/tasks/${encodeURIComponent(item.taskId)}`)}>{taskTitle}</TextAction>:taskTitle}<span className="tray-reason tray-ellipsis" title={detail}>{[item.repo?.label ?? task?.repo?.label, status.label, detail?.toLowerCase() === status.label.toLowerCase() ? undefined : detail].filter(Boolean).join(" · ")}</span></>}
            actions={action && <Button variant={item.id === model.recommendedId ? "primary" : "secondary"} size="sm" aria-busy={busy && busyItem === item.id} aria-disabled={busy || sessionEnded || settled.has(`${item.id}:${item.since}`)} disabled={sessionEnded} title={action.label} onClick={() => { if (!settled.has(`${item.id}:${item.since}`)) perform(action, item); }}><span className="tray-action__label">{busy && busyItem === item.id ? "Working…" : settled.has(`${item.id}:${item.since}`) ? "Done" : rowLabel(action.label)}</span></Button>}
          />;
        })}
      </section> : <section className="tray-clear" aria-label="Needs you"><span className="tray-check"><Icon name="check-circle" /></span><span><strong>Nothing needs you</strong>{model.lastReview !== null && <span className="tray-reason">Last review cleared {timeOnly(model.lastReview)}</span>}</span></section>}
      {model.active.length > 0 ? <section className="tray-section tray-running-section" aria-label="Running"><div className="tray-section-heading"><SectionHeading>Running</SectionHeading><TextAction href={appHref("/sessions")} onClick={navigate("/sessions")}>All {snapshot.counts?.running ?? model.active.length} in Tasks</TextAction></div>
        {model.active.slice(0, 2).map(task => <ListRowLink key={task.id} className="tray-running" href={appHref(`/tasks/${encodeURIComponent(task.id)}`)} onClick={navigate(`/tasks/${encodeURIComponent(task.id)}`)}>
          <AgentMark agent={runnerAgent(task.executor ?? "unknown")} size={20} labelled={false} /><span className="tray-grow"><strong className="tray-ellipsis" title={shortTitle(task)}>{shortTitle(task)}</strong><span className="tray-running-caption"><span className="tray-phase">{taskStatus(task).label}</span><span className="tray-ellipsis">{[durationWords(snapshot!.at - (task.attemptStartedAt ?? task.updatedAt)), task.repo?.label].filter(Boolean).map(part => `\u00a0· ${part}`).join("")}</span></span></span><span className="tray-chevron"><Icon name="chevron-right" /></span>
        </ListRowLink>)}
        {waitingRow}
      </section> : waitingRow}
      <section ref={strip} className="tray-executors" aria-label="Executors">{model.executors.filter(executor => executorValue(executor, snapshot!.at) !== "off").map(executor => {
        const value = executorValue(executor, snapshot!.at);
        const usage = executorUsage(executor, snapshot!.at);
        const readiness = executorEligibility(executor, snapshot.at);
        const valueStatus = value === "?" || value === "—" ? { ...readiness, tone: "muted" } : value.endsWith("%") ? executorPace(executor, snapshot) : readiness;
        const label = `${agentInfo(executor.agent).name}: ${readiness.label} · ${readiness.detail}${readiness.age ? ` · ${readiness.age}` : ""} · ${executorPace(executor, snapshot).label}${executor.reason ? ` · ${executor.reason}` : ""} · ${executor.slots.used}/${executor.slots.max} parallel tasks${usage.meter !== null ? ` · ${usage.summaryUsed}${executor.pacePct != null ? ` · pace ${Math.round(executor.pacePct)}%` : ""}` : ""}`;
        return <TextAction data-executor className={`tray-executor${value === "off" ? " tray-executor--off" : ""}${value === "out" ? " tray-executor--out" : ""}`} key={executor.id} href={appHref("/settings/agents")} onClick={navigate("/settings/agents")} aria-label={label} title={label}><span className="tray-executor-mark"><AgentMark agent={markAgent(executor.id, executor.account)} size={16} labelled={false} /></span><span className={`tray-executor-value tray-executor-value--${value === "off" ? "off" : value === "out" ? "bad" : ({ good: "good", warn: "warn", bad: "bad" } as Record<string, string>)[valueStatus.tone] ?? "muted"}`}>{value}</span></TextAction>;
      })}<TextAction data-overflow hidden className="tray-executor tray-muted" href={appHref("/settings/agents")} onClick={navigate("/settings/agents")} />{offExecutors.length > 0 && <TextAction className="tray-executor tray-executor--off tray-muted" title={`Turned off or unable to take work: ${offExecutors.map(offExecutorLabel).join(" · ")}`} href={appHref("/settings/agents")} onClick={navigate("/settings/agents")}><span className="tray-executor-mark"><AgentMark agent={markAgent(offExecutors[0]!.id, offExecutors[0]!.account)} size={16} labelled={false} /></span>{offExecutors.length} off</TextAction>}<span className="tray-grow" /><span className="tray-reason">executors</span></section>
    </>}
    {dialogs.dialog}
    </main>
    {/* Outside the scroll area so a full popover still shows why Done went back to Yes. */}
    {error && <p role="alert" className="tray-error">{error}</p>}
    <div className="tray-actions">
      <nav className="tray-footer" aria-label="pacer actions">
        <ButtonLink aria-keyshortcuts="Meta+N" size="sm" variant="primary" href={appHref("/tasks/new")} onClick={navigate("/tasks/new")}>New task <Kbd>⌘N</Kbd></ButtonLink>
        <ButtonLink aria-keyshortcuts="Meta+O" size="sm" href={appHref("/")} onClick={navigate("/")}>Open pacer <Kbd>⌘O</Kbd></ButtonLink>
        <span className="tray-grow" />
        <IconButton variant="quiet" type="button" title={pauseLabel} aria-label={pauseLabel} disabled={!snapshot || busy || sessionEnded} onClick={() => act(() => api.call(snapshot?.pause ? "delegation.resume" : "delegation.pause", snapshot?.pause ? {} : { for: "1h" }))}><Icon name={snapshot?.pause ? "play" : "pause"} /></IconButton>
        <IconButton ref={moreButton} variant="quiet" type="button" className={menuOpen ? "tray-more-open" : undefined} title="More" aria-label="More" aria-expanded={menuOpen} aria-controls="tray-menu" onClick={() => { setMenuOpen(!menuOpen); setStrategiesOpen(false); }}><Icon name="more" /></IconButton>
      </nav>
      {/* Local menu: DS ActionMenu supports plain labels, not strategy expansion, shortcut hints or dividers. */}
      {menuOpen && <nav ref={menu} id="tray-menu" className="tray-menu" aria-label="More actions">
        <Button variant="quiet" type="button" aria-expanded={strategiesOpen} aria-controls="tray-strategies" onClick={() => setStrategiesOpen(!strategiesOpen)} className="tray-menu-item"><Icon name="strategy" /><span className="tray-grow">Strategy</span><span className="tray-reason">{snapshot?.strategies?.flatMap(s => typeof s !== "string" && s.active ? [s.name] : [])[0] ?? snapshot?.budget?.strategy ?? snapshot?.mode?.strategy}</span><span className={strategiesOpen ? "tray-chevron tray-chevron--down" : "tray-chevron"}><Icon name="chevron-right" /></span></Button>
        {strategiesOpen && <div id="tray-strategies" className="tray-strategies">{snapshot?.strategies?.length ? snapshot.strategies.map(strategy => {
          const name = typeof strategy === "string" ? strategy : strategy.name;
          const active = typeof strategy !== "string" ? strategy.active : snapshot.budget?.strategy === name;
          return <Button key={name} type="button" disabled={busy || sessionEnded} aria-pressed={active} onClick={() => act(async () => { await api.call("strategy.use", { name }); setStrategiesOpen(false); setMenuOpen(false); })}>{name}{active && <span aria-label="Active"><Icon name="check-circle" /></span>}</Button>;
        }) : <span className="tray-notice">No strategies available</span>}</div>}
        {ipc.desktop && <label className="tray-menu-item"><svg className="tray-login-icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 3v9M6.3 7.3a8 8 0 1 0 11.4 0" /></svg><span className="tray-grow">Open at login</span><Switch aria-label="Open at login" checked={login ?? false} disabled={login === null || busy} onChange={event => { const enabled = event.currentTarget.checked; act(async () => { setLogin(await ipc.loginItem(enabled)); }); }} /></label>}
        <TextAction aria-keyshortcuts="Meta+Comma" className="tray-menu-item" href={appHref("/settings")} onClick={navigate("/settings")}><Icon name="settings" /><span className="tray-grow">Settings</span><Kbd>⌘,</Kbd></TextAction>
        {ipc.desktop && <><div className="tray-menu-divider" /><Button aria-keyshortcuts="Meta+Q" className="tray-menu-item" variant="quiet" type="button" onClick={() => act(ipc.quit)}><span className="tray-menu-icon-slot" /><span className="tray-grow">Quit pacer</span><Kbd>⌘Q</Kbd></Button></>}
      </nav>}
    </div>
  </div></DensityProvider>;
}
