import { isMacPlatform } from "../keys/commands";
import { applyDensity, savedDensity, DENSITY_KEY } from "../density";
import { counts as snapshotCounts } from "../../../src/view-model/selectors";
import { DensityContext, DensityProvider } from '../ds/Density';
import { Skeleton } from "../ds/Patterns";
import { SectionHeading } from "../ds/SectionHeading";
import type { ComponentChildren } from "preact";
import { useContext, useEffect, useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import { Mark } from "../ds/Mark";
import type { StoreState } from "../data/store";
import type { Route } from "../router";
import { AppLink } from "../navigation";
import { pageOwnsTitle, routes } from "../router";
import { Rail, settingsAttention } from "./Rail";
import { TaskContext } from "../screens/task-shared";
import { SettingsPanel, SettingsPanelData } from "./SettingsPanel";
import { NarrowContext, PANEL_MEDIA, useMedia, useNarrow } from "./narrow";
import { agentInfo } from "../../../src/view-model/agents";
import { modeWords } from "../../../src/view-model/words";
import { CommandTrigger } from "./CommandTrigger";
import { StrategyQuickAccessPopup } from "./StrategyQuickAccess";
import { useNotifications } from "../data/notification-context";
import { useNavigation } from "../navigation";
import { OfflineNotice, updateInProgress } from "./OfflineNotice";
import { DesktopWarningBar, useDesktopWarning } from "./DesktopConnection";
import { TopBar } from "./TopBar";
import { StatusBar } from "./StatusBar";
import { isDesktop, windowControls } from "../data/desktop";
import { registerViewClose } from "./shell-commands";
import { commands, keys } from "../keys/instance";
import { SidePanel } from "../ds/SidePanel";
import { AppFrame } from "./AppFrame";
import { panelCommands, usePanelState } from "./panels";
import { FrameContext, type FrameHeading } from "./slots";
import { DOCK_ID, TerminalDock } from "./TerminalDock";
import { activeRepo } from "./narrow";
import { assistantPage, assistantView, useAssistantHost, useAssistantView } from "./assistant-entry";

/** The sheet loads after first paint so it stays out of the main bundle. Older services never load it. */
function AssistantLoader(props: { route: Route; narrow: boolean; repo: string | null; repoLabel: string | null; onNewTask: () => void }) {
  const View = useAssistantHost();
  useEffect(() => { if (!View) assistantPage.load(); }, []);
  return View ? <View {...props} /> : null;
}

interface LayoutCloseState {
  /** The assistant's full view is up: ⌘W collapses it before anything behind it closes. */
  assistant?: () => boolean; dockAvailable: boolean; dockOpen: boolean; workPanels: boolean; newTaskPanels: boolean; tasksPanels: boolean; tracePanels: boolean; agentsPanels: boolean; setupPanels: boolean; inspectorOpen: boolean; taskPanels: boolean; detailsOpen: boolean; scopeOpen: boolean; tasksOpen: boolean; hasLeft: boolean; leftOpen: boolean;
  setDockOpen: (open: boolean) => void; setInspectorOpen: (open: boolean) => void; setDetailsOpen: (open: boolean) => void; setScopeOpen: (open: boolean) => void; setTasksOpen: (open: boolean) => void; setLeftOpen: (open: boolean) => void;
}
interface LayoutCloseDocument {
  querySelector(selector: string): { parentElement: { querySelector(selector: string): { disabled: boolean; click(): void } | null } | null } | null;
}
/** An open dialog closes before any panel. Native dialogs take the same cancel path as Escape; ARIA modals use their own Close button. The last open dialog is the topmost. */
interface CloseableDialog { tagName: string; dispatchEvent(event: Event): boolean; querySelector(selector: string): { click(): void } | null }
export function closeOpenDialog(document: { querySelectorAll(selector: string): ArrayLike<CloseableDialog> }): boolean {
  const open = document.querySelectorAll('dialog[open], [role="dialog"][aria-modal="true"]'), top = open[open.length - 1];
  if (!top) return false;
  if (top.tagName === "DIALOG") { top.dispatchEvent(new Event("cancel", { cancelable: true })); return true; }
  const close = top.querySelector('button[aria-label="Close"]');
  if (!close) return false;
  close.click();
  return true;
}
/** The same close cascade used by the desktop command, with a small document seam for tests. */
export function closeLayoutView(state: LayoutCloseState, document: LayoutCloseDocument): boolean {
  const { assistant, dockAvailable, dockOpen, workPanels, newTaskPanels, tasksPanels, tracePanels, agentsPanels, setupPanels, inspectorOpen, taskPanels, detailsOpen, scopeOpen, tasksOpen, hasLeft, leftOpen, setDockOpen, setInspectorOpen, setDetailsOpen, setScopeOpen, setTasksOpen, setLeftOpen } = state;
  if (assistant?.()) return true;
  // Reuse the selected workspace tab's existing close action, including its state cleanup.
  const tab = document.querySelector('[id^="workspace-panels-"][role="tab"][aria-selected="true"]');
  const close = tab?.parentElement?.querySelector('button[aria-label^="Close "]');
  if (close && !close.disabled) { close.click(); return true; }
  if (dockAvailable && dockOpen) { setDockOpen(false); return true; }
  if ((workPanels || newTaskPanels || tasksPanels || tracePanels || agentsPanels) && inspectorOpen) { setInspectorOpen(false); return true; }
  if (taskPanels && detailsOpen) { setDetailsOpen(false); return true; }
  if (workPanels && scopeOpen) { setScopeOpen(false); return true; }
  if (taskPanels && tasksOpen) { setTasksOpen(false); return true; }
  if ((hasLeft || setupPanels) && leftOpen) { setLeftOpen(false); return true; }
  return false;
}

const SETTINGS = new Set(["settings", "hosts", "add-executor"]);
/** Screens that fill the main area edge to edge, down to the bottom: the Ask pacer launcher floats over them instead of reserving space. */
const FILL_ROUTES = new Set<string>(["canvas"]);
const NEEDS_READ_MODEL = new Set(["dispatch", "review"]);
/** Compact desktop header and rail; narrow screens keep touch navigation. AppFrame owns the regions. */
export function Layout({ route, loadingRoute = route, state, title, onDelegate = () => {}, children }: { route: Route; loadingRoute?: Route; state: StoreState; title: string; onDelegate?: () => void; children: ComponentChildren }) {
  const narrow = useNarrow(route.query);
  const [offlineBanner, setOfflineBanner] = useState(false);
  const desktopWarning = useDesktopWarning();
  useEffect(() => { setOfflineBanner(false); if (state.connected) return; const timer = setTimeout(() => setOfflineBanner(true), 2000); return () => clearTimeout(timer); }, [state.connected]);
  const [density, setDensity] = useState(savedDensity);
  useEffect(() => {
    const sync = (event?: Event) => {
      if (event instanceof StorageEvent && event.key !== null && event.key !== DENSITY_KEY) return;
      const value = event instanceof CustomEvent && event.detail === "compact" ? "compact"
        : event instanceof CustomEvent ? "normal" : savedDensity();
      applyDensity(value);
      setDensity(value);
    };
    sync();
    window.addEventListener("pacer:density", sync);
    window.addEventListener("storage", sync);
    return () => { window.removeEventListener("pacer:density", sync); window.removeEventListener("storage", sync); };
  }, []);
  const context = useContext(TaskContext), Panel = context ? SettingsPanelData : SettingsPanel;
  const [settingsOpen, setSettingsOpen] = usePanelState("settings", true);
  const [setupRailOpen, setSetupRailOpen] = usePanelState("setup.rail", true);
  const leftOpen = route.name === "setup" ? setupRailOpen : settingsOpen;
  const setLeftOpen = route.name === "setup" ? setSetupRailOpen : setSettingsOpen;
  const [dockOpen, setDockOpen] = usePanelState("dock", false);
  const opener = useRef<HTMLElement | null>(null);
  const [palette, setPalette] = useState(false), [setupOpen, setSetupOpen] = useState(false);
  const { navigate: navigateTo } = useNavigation(), navigateRef = useRef(navigateTo), navigate: typeof navigateTo = target => navigateRef.current(target), notifications = useNotifications(), [activeSetup, setActiveSetup] = useState<string | null>(null);
  navigateRef.current = navigateTo;
  // The menu is its own chunk; it loads once the shell is up, so opening it is instant but it stays out of app.js.
  const [Palette, setLoaded] = useState<typeof import("./CommandPalette").CommandPalette | null>(null);
  const [loadAttempt, setLoadAttempt] = useState(0), wantOpen = useRef(false);
  // A failed chunk load is retried the next time the menu is asked for, and that request opens it once the chunk arrives.
  useEffect(() => {
    void import("./CommandPalette").then(module => {
      setLoaded(() => module.CommandPalette);
      if (wantOpen.current) { wantOpen.current = false; setPalette(true); }
    }, () => { wantOpen.current = false; });
  }, [loadAttempt]);
  // Where focus goes when the menu closes. WebKit (Safari, the desktop shell) does not focus a button on click, so the
  // title-bar button hands itself over; ⌘K returns to whatever had focus, else to that button.
  const paletteReturn = useRef<HTMLElement | null>(null);
  const triggerFor = (trigger?: HTMLElement) => {
    const here = document.activeElement instanceof HTMLElement && document.activeElement !== document.body ? document.activeElement : null;
    paletteReturn.current = trigger ?? here ?? document.querySelector<HTMLElement>("[data-command-trigger]");
  };
  const togglePalette = (trigger?: HTMLElement) => { triggerFor(trigger); if (Palette) setPalette(open => !open); else { wantOpen.current = true; setLoadAttempt(n => n + 1); } };
  const showStatusBar = !narrow && route.name !== "setup";
  // Side panels and the dock show only from 768px, so their shortcuts never toggle something hidden.
  const wide = useMedia(PANEL_MEDIA, true);
  const hasLeft = !narrow && wide && SETTINGS.has(route.name) && !state.sessionEnded;
  // A task's screen fills the Sessions list on the left and its session details on the right.
  const workPanels = !narrow && wide && !!context && !state.sessionEnded && route.name === "dispatch";
  const [scopeOpen, setScopeOpen] = usePanelState(`${route.name}.scope`, route.name !== "dispatch", route.name === "dispatch");
  // Panels beside a session, or a chat and its list, start open only where they leave it room; a saved choice always wins.
  const roomy = typeof matchMedia === "function" && matchMedia("(min-width: 1100px)").matches;
  const assistantAvailable = !!context && route.name !== "setup" && route.name !== "loading" && !state.sessionEnded && state.features.ops.has("assistant.status");
  const scopePanel = workPanels;
  // The assistant's full view covers the content area: the page's own side panels are hidden (not unmounted) and the
  // panel toggles, ⌘B and ⌥⌘B, show or hide the full view's chats and details instead, where there is room for them.
  const assistantPanels = useAssistantView(), assistantFull = assistantPanels.full && !narrow && wide;
  const assistantRoom = useMedia("(min-width: 1100px)", true) && assistantFull;
  // Dispatcher › Agents opens the inspector for its agent list itself; other settings pages keep it closed.
  const [inspectorOpen, setInspectorOpen] = usePanelState(`${route.name}.inspector`, route.name !== "dispatch" && route.name !== "settings", route.name === "dispatch");
  const newTaskPanels = !narrow && wide && route.name === "new-task";
  // The Tasks board fills the right panel with the selected task; its own task route (with an id) renders Trace instead.
  const tasksPanels = !narrow && wide && route.name === "sessions" && !route.id;
  const tracePanels = !narrow && wide && ((route.name === "sessions" && !!route.id) || route.name === "task-review" || route.name === "task-failure");
  // Dispatcher › Agents puts its agent list, and Who can run what its profiles and task preview, in the right panel.
  const agentsPanels = !narrow && wide && route.name === "settings" && (route.section === "agents" || route.section === "rules");
  const setupPanels = !narrow && wide && route.name === "setup";
  // The canvas lists its boards and revisions in the right panel.
  const canvasPanels = !narrow && wide && route.name === "canvas";
  const taskPanels = !narrow && wide && route.name === "terminal" && !!context && !state.sessionEnded;
  const rightInspector = workPanels || newTaskPanels || tasksPanels || tracePanels || agentsPanels || canvasPanels;
  const [tasksOpen, setTasksOpen] = usePanelState("tasks", roomy);
  const [detailsOpen, setDetailsOpen] = usePanelState("session-details", roomy);
  const [actionSlot, setActionSlot] = useState<HTMLElement | null>(null);
  const [titleSlot, setTitleSlot] = useState<HTMLElement | null>(null), [leftSlot, setLeftSlot] = useState<HTMLElement | null>(null);
  const [rightSlot, setRightSlot] = useState<HTMLElement | null>(null), [heading, setHeading] = useState<FrameHeading | null>(null);
  const [headerSlot, setHeaderSlot] = useState<HTMLElement | null>(null);
  const slots = useMemo(() => ({ title: titleSlot, actions: actionSlot, left: leftSlot, right: rightSlot, header: headerSlot, inline: !taskPanels && !workPanels && !newTaskPanels && !tasksPanels && !tracePanels && !agentsPanels && !setupPanels && !canvasPanels, heading: setHeading,
    sessions: scopePanel ? { open: scopeOpen, toggle: () => setScopeOpen(!scopeOpen) } : taskPanels ? { open: tasksOpen, toggle: () => setTasksOpen(!tasksOpen) } : undefined,
    details: rightInspector ? { open: inspectorOpen, toggle: () => setInspectorOpen(!inspectorOpen) } : taskPanels ? { open: detailsOpen, toggle: () => setDetailsOpen(!detailsOpen) } : undefined }), [titleSlot, actionSlot, leftSlot, rightSlot, headerSlot, taskPanels, tasksOpen, detailsOpen, scopePanel, scopeOpen, inspectorOpen, newTaskPanels, tasksPanels, tracePanels, agentsPanels, setupPanels, canvasPanels, rightInspector, route.name]);
  // One terminal screen at a time, and only where the full desktop frame (and a service connection) exists.
  const dockAvailable = showStatusBar && wide && !!context && route.name !== "terminal" && !state.sessionEnded;
  const toggleDock = () => {
    const here = document.activeElement instanceof HTMLElement && document.activeElement !== document.body ? document.activeElement : null;
    // Opening remembers the opener; closing from outside the dock keeps focus where it is.
    if (!dockOpen || (here && !here.closest(".pc-dock"))) opener.current = here;
    setDockOpen(!dockOpen);
  };
  useLayoutEffect(() => {
    if (assistantFull) {
      const toggle = (side: "chats" | "details") => () => assistantView.set({ [side]: !assistantView.get()[side] });
      const offs = panelCommands(assistantRoom ? toggle("chats") : undefined, dockAvailable ? toggleDock : undefined, assistantRoom ? toggle("details") : undefined).map(command => commands.register(command));
      return () => offs.forEach(off => off());
    }
    const offs = panelCommands(scopePanel ? () => setScopeOpen(!scopeOpen) : hasLeft || setupPanels ? () => setLeftOpen(!leftOpen) : taskPanels ? () => setTasksOpen(!tasksOpen) : undefined,
      dockAvailable ? toggleDock : undefined, rightInspector ? () => setInspectorOpen(!inspectorOpen) : taskPanels ? () => setDetailsOpen(!detailsOpen) : undefined).map(command => commands.register(command));
    return () => offs.forEach(off => off());
  }, [hasLeft, leftOpen, taskPanels, tasksOpen, detailsOpen, dockAvailable, dockOpen, scopePanel, scopeOpen, inspectorOpen, newTaskPanels, tasksPanels, tracePanels, agentsPanels, setupPanels, rightInspector, route.name, assistantFull, assistantRoom]);
  useLayoutEffect(() => {
    if (!isDesktop()) return;
    return registerViewClose(commands, { apple: isMacPlatform(), hide: () => { void windowControls().close(); }, close: () => {
      return closeOpenDialog(document) || closeLayoutView({ assistant: assistantView.close, dockAvailable, dockOpen, workPanels, newTaskPanels, tasksPanels, tracePanels, agentsPanels, setupPanels, inspectorOpen, taskPanels, detailsOpen, scopeOpen, tasksOpen, hasLeft, leftOpen, setDockOpen, setInspectorOpen, setDetailsOpen, setScopeOpen, setTasksOpen, setLeftOpen }, document);
    } });
  }, [dockAvailable, dockOpen, workPanels, newTaskPanels, tasksPanels, tracePanels, agentsPanels, setupPanels, inspectorOpen, taskPanels, detailsOpen, scopeOpen, tasksOpen, hasLeft, leftOpen, route.name]);
  // Dispatcher commands exist only where the service offers the operation (UI-13).
  const paused = !!state.snapshot?.pause, ops = state.features.ops, api = context?.api;
  // The UI has its own API client, separate from the store's snapshot transport.
  useLayoutEffect(() => { api?.setConnected?.(state.connected); }, [api, state.connected]);
  const planner = state.snapshot?.planner, mode = state.snapshot?.mode?.mode;
  const pacing = planner && mode ? `Settings · ${agentInfo(planner.agent).name} is in ${modeWords(mode)} mode` : "Settings";
  // The active saved setup is read (an existing operation) when the menu opens, so its row can say which one is on.
  useEffect(() => {
    if (!palette || !api || !ops.has("strategy.list")) return;
    let live = true;
    void api.call<{ name: string; active?: boolean }[]>("strategy.list", {}).then(rows => { if (live) setActiveSetup(rows.find(row => row.active)?.name ?? null); }, () => {});
    return () => { live = false; };
  }, [palette, api, ops]);
  useEffect(() => {
    if (!api || !state.snapshot) return;
    const fail = (error: unknown) => notifications?.notify({ key: "dispatch-command", tone: "error", title: "Could not change dispatching", message: error instanceof Error ? error.message : undefined });
    const offs = [
      ...(state.connected && ops.has(paused ? "delegation.resume" : "delegation.pause") ? [commands.register(paused
        ? { id: "dispatch.resume", title: "Resume dispatch", sub: "New tasks start again", group: "Dispatcher", icon: "play", keywords: "unpause continue", run: () => { void api.call("delegation.resume", {}).catch(fail); } }
        : { id: "dispatch.pause", title: "Pause dispatch", sub: "Running tasks finish; nothing new starts", group: "Dispatcher", icon: "command-pause", keywords: "stop hold", run: () => { void api.call("delegation.pause", { for: "1h" }).catch(fail); } })] : []),
      ...(state.connected && ops.has("strategy.use") ? [commands.register({ id: "dispatch.setup", opensDialog: true, title: "Switch saved setup…", sub: activeSetup ? `Active: ${activeSetup}` : undefined, group: "Dispatcher", icon: "command-setup", keywords: "strategy routing profile", run: () => setSetupOpen(true) })] : []),
      commands.register({ id: "dispatch.budget", title: "Budget & pacing", sub: pacing, group: "Dispatcher", icon: "settings", keywords: "planner quota limit", run: () => navigate(routes.settings("planner")) }),
    ];
    return () => offs.forEach(off => off());
  }, [api, paused, ops, !state.snapshot, state.connected, notifications, activeSetup, pacing]);
  const searchable = route.name !== "setup" && route.name !== "loading";
  useEffect(() => {
    if (!searchable) return;
    return commands.register({ id: "search.open", title: "Search", group: "Go to", keys: "Mod-k", hidden: true, run: () => togglePalette() });
  }, [searchable, Palette]);
  const firstRun = useRef(true);
  useEffect(() => {
    if (firstRun.current) { firstRun.current = false; return; }
    if (dockOpen) document.getElementById(DOCK_ID)?.focus();
    else { (opener.current?.isConnected ? opener.current : document.getElementById("main-content"))?.focus(); opener.current = null; }
  }, [dockOpen]);
  const repo = activeRepo(route.query), repoLabel = state.snapshot?.repos?.find(r => r.key === repo)?.label ?? null;
  if (state.sessionEnded) return <main className="session-ended"><Mark /><h1>Session ended.</h1><p>Run <code>pacer open</code>.</p></main>;
  const counts = state.snapshot ? snapshotCounts(state.snapshot) : null;
  const loading = !state.snapshot;
  const outdated = !loading && NEEDS_READ_MODEL.has(route.name) && !state.features.readModel;
  // Dispatcher still relies on the shell for its h1 on narrow layouts; settings (including Assistant) own PageHead.
  const assistantToggles = assistantRoom ? {
    left: { open: assistantPanels.chats, toggle: () => assistantView.set({ chats: !assistantPanels.chats }) },
    right: { open: assistantPanels.details, toggle: () => assistantView.set({ details: !assistantPanels.details }), label: "chat details", keys: isMacPlatform() ? "Alt+Meta+B" : "Alt+Control+B" },
  } : {};
  const topBar = <TopBar narrow={narrow} title={assistantFull ? "Assistant" : title} planner={state.snapshot?.planner ?? null} mode={state.snapshot?.mode?.mode ?? ""} connected={state.connected} lastUpdate={state.snapshot?.at ?? null} onDelegate={onDelegate} delegate={route.name !== "dispatch"} pageTitle={assistantFull || narrow && route.name === "dispatch" || route.name !== "new-task" && (route.name !== "sessions" || !!route.id) && route.name !== "terminal" && !pageOwnsTitle(route) && route.name !== "dispatch" && route.name !== "review" && route.name !== "plugin" && route.name !== "settings" && route.name !== "add-executor" && (route.name !== "hosts" || (!!route.alias && !!state.snapshot?.hosts?.some(host => host.alias === route.alias)))} plannerFigure={route.name !== "dispatch"} search={searchable ? <CommandTrigger onOpen={togglePalette} /> : undefined} narrowSearch={searchable ? <CommandTrigger narrow onOpen={togglePalette} /> : undefined} brand={<AppLink className="pc-topbar__home" to={routes.dispatch()} query={route.query} aria-label="pacer home"><Mark size={18} wordmark={false} /></AppLink>} panels={assistantFull ? { ...assistantToggles, ...(dockAvailable ? { dock: { open: dockOpen, toggle: toggleDock } } : {}) } : { ...(scopePanel ? { left: { open: scopeOpen, toggle: () => setScopeOpen(!scopeOpen) } } : hasLeft || setupPanels ? { left: { open: leftOpen, toggle: () => setLeftOpen(!leftOpen) } } : taskPanels ? { left: { open: tasksOpen, toggle: () => setTasksOpen(!tasksOpen) } } : {}),
      ...(dockAvailable ? { dock: { open: dockOpen, toggle: toggleDock } } : {}), ...(rightInspector ? { right: { open: inspectorOpen, toggle: () => setInspectorOpen(!inspectorOpen), label: "Inspector", keys: isMacPlatform() ? "Alt+Meta+B" : "Alt+Control+B" } } : taskPanels ? { right: { open: detailsOpen, toggle: () => setDetailsOpen(!detailsOpen), label: "details panel", keys: isMacPlatform() ? "Alt+Meta+B" : "Alt+Control+B" } } : {}) }}
    heading={heading} context={setTitleSlot} actions={setActionSlot} showActions={route.name !== "setup"} />;
  const settings = SETTINGS.has(route.name) && (hasLeft
    ? <SidePanel side="left" label="Settings" bar={false} open={leftOpen} onToggle={setLeftOpen}><Panel route={route} counts={counts} snapshot={state.snapshot} embedded /></SidePanel>
    : <Panel route={route} counts={counts} snapshot={state.snapshot} />);
  const setupRail = setupPanels && <SidePanel side="left" label="Setup steps" wide bar={false} open={leftOpen} onToggle={setLeftOpen}><div id="pc-side-panel-left" ref={setLeftSlot} className="pc-frame-slot" /></SidePanel>;
  const tasks = taskPanels && <SidePanel side="left" label="Workspace" resize={{key:"pacer.workspace.left-width",initial:272,min:200,max:480}} wide bar={false} contentToggle open={tasksOpen} onToggle={setTasksOpen}><div ref={setLeftSlot} className="pc-frame-slot" /></SidePanel>;
  const details = taskPanels && <SidePanel side="right" label="Task" resize={{key:"pacer.workspace.right-width",initial:320,min:260,max:560}} open={detailsOpen} onToggle={setDetailsOpen} bar={false}><div ref={setRightSlot} className="pc-frame-slot" /></SidePanel>;
  return <NarrowContext.Provider value={narrow}><FrameContext.Provider value={slots}><DensityProvider value={density}><AppFrame narrow={narrow} covered={assistantFull}
    header={setHeaderSlot}
    top={narrow && route.name === "setup" ? null : topBar}
    activity={<Rail terminal={dockAvailable ? {open:dockOpen,toggle:toggleDock} : undefined} route={route} counts={counts} narrow={narrow} settingsAttention={settingsAttention(state.snapshot)} />}
    left={settings || setupRail || tasks || (scopePanel && scopeOpen && <aside className="pc-side-panel pc-side-panel--left pc-side-panel--wide pc-scope-panel" aria-label="Scope"><div id="pc-side-panel-left" ref={setLeftSlot} className="pc-frame-slot" /></aside>)}
    right={details || (rightInspector && inspectorOpen && <aside className="pc-side-panel pc-side-panel--right" aria-label="Inspector"><div id="pc-side-panel-right" ref={setRightSlot} className="pc-frame-slot" /></aside>)}
    live={offlineBanner && !state.connected && state.snapshot ? <OfflineNotice lastUpdate={state.snapshot.at} updating={updateInProgress(state.jobs)} /> : desktopWarning ? <DesktopWarningBar warning={desktopWarning} /> : state.connected && state.snapshot?.service?.waiting?.kind === "folder" ? <div className="connection-bar"><span className="connection-bar__glyph" aria-hidden="true">◐</span><span>pacer is waiting to read {state.snapshot.service.waiting.path}. The app remains available while it waits.</span></div> : null}
    mainClass={`pc-main${taskPanels?" pc-main--workbench":""}${loading || !outdated && ["task-failure","task-review","new-task","insights","assistant","canvas","dispatch","review","settings","hosts","add-executor","sessions","terminal","setup"].includes(route.name)?" pc-main--canvas":""}${!loading && !outdated && FILL_ROUTES.has(route.name)?" pc-main--fill":""}`}
    main={loading ? <Skeleton layout={SETTINGS.has(loadingRoute.name) ? "settings" : ["task-review", "task-failure"].includes(loadingRoute.name) ? "task" : loadingRoute.name === "sessions" ? (loadingRoute.id ? "task" : "list") : loadingRoute.name === "review" ? "list" : "dashboard"} label={loadingRoute.name === "sessions" && loadingRoute.id ? "Loading the task" : `Loading ${loadingRoute.name === "sessions" ? "tasks" : loadingRoute.name === "review" ? "Needs you" : SETTINGS.has(loadingRoute.name) ? "settings" : "Dispatch"}`} /> : route.name === "loading" ? <p role="status">Checking setup…</p> : outdated ? <section className="pc-notice"><SectionHeading>Update pacer to use this view</SectionHeading><p>This screen needs a newer pacer service. Run <code>pacer update</code>, then reload this page.</p></section> : <DensityContext.Provider value={SETTINGS.has(route.name) ? "settings" : density}>{children}</DensityContext.Provider>}
    overlay={assistantAvailable && <AssistantLoader route={route} narrow={narrow} repo={repo} repoLabel={repoLabel} onNewTask={onDelegate} />}
    dock={dockAvailable && dockOpen && <TerminalDock query={route.query} folder={(route.name === "sessions" && route.id ? state.snapshot?.tasks.find(task => task.id === route.id)?.worktree : undefined) ?? state.snapshot?.repos?.find(item => item.key === repo)?.path} close={toggleDock} />}
    status={showStatusBar && <StatusBar route={route} snapshot={state.snapshot} registry={keys} terminal={dockAvailable ? { open: dockOpen, toggle: toggleDock } : undefined} />}
  /></DensityProvider>{setupOpen && <StrategyQuickAccessPopup route={route} close={() => setSetupOpen(false)} />}{palette && Palette && <Palette snapshot={state.snapshot} returnFocus={() => paletteReturn.current} close={() => setPalette(false)} />}</FrameContext.Provider></NarrowContext.Provider>;
}
