import { ago } from "../../../../src/view-model/time";
import { ImmediateSave, ReleaseRange } from "../../ds/ImmediateSave";
import { ImmediateSetting } from "./ImmediateSetting";
import { applyDensity, savedDensity, DENSITY_KEY } from "../../density";
import {SettingsPath} from "./PathText";
import { useDiagnosticsStatus } from "../../data/diagnostics-status";
import { displayPath } from "./presentation";
import { assistantPreferences, setAssistantPreferences, watchAssistantPreferences } from "../../shell/assistant-preferences";
import { containTooltipEscape } from "./shared";
import { Tooltip } from "../../ds/Tooltip";
import { markAgent } from "../../../../src/view-model/agents";
import { percentage, accountLabel } from "../../../../src/view-model/words";
import { LazyAgents } from "./LazyAgents";
import { DispatcherHead, isDispatcherTab } from "./DispatcherTabs";
import { PluginsSection } from "./Plugins";
import { MachineSection } from "./Machines";
export { TaskBackendField } from "./Machines";
import { AddExecutor } from "./AddExecutor";
import { HostDetail } from "./Hosts";
import { PairingView } from "./Pairing";
import { UpdatesSection, type UpdateReport } from "./Updates";
import { LazyDispatcher } from "./LazyDispatcher";
import { LazyAssistantSettings } from "./LazyAssistantSettings";

import { withQuery, type RouteQuery } from "../../router";
import { DensityContext } from "../../ds/Density";
import { settingsPageId, settingsPageTitle } from "../../settings-pages";
import { SettingRow } from "../../ds/SettingRow";
import { Cluster, Page, Stack } from "../../ds/Page";
import { Card } from "../../ds/Patterns";
import { UsageMeter } from "../../ds/UsageMeter";
import { modeWords, toneFor } from "../../../../src/view-model/words";
import { StatusDot } from "../../ds/StatusDot";
import { updateIndicator, type ShellAppUpdate } from "../../../../src/view-model/app-update";
import { useShellAppUpdate } from "./AppUpdate";
import { DiagnosticsSection } from "./Diagnostics";
import { PageHead } from "../../shell/slots";
import {
  Checkbox,
  Switch,
  Disclosure,
  Range,
  TextInput,
} from "../../ds/Controls";
import { ChoicePicker } from "../../ds/ChoicePicker";
import { notificationSoundOptions } from "../../../../src/view-model/notification-sounds";
import { clock } from "../../../../src/view-model/time";
import { spendCopy } from "../../../../src/view-model/copy";
import { useDialogs } from "../../ds/useDialogs";
import {
  accountNeedsSignIn,
  accountStatus,
  executorLabel,
} from "../../../../src/view-model/words";
import { StatusPill } from "../../ds/StatusPill";
import {
  capacityNote,
  executorReadiness,
  machineHardCap,
} from "../../../../src/view-model/capacity";
import { usageView, windowWords, resetWords, captionReset } from "../../../../src/view-model/usage";
import { desktopHost } from "../../data/desktop";
import { applyTheme, THEME_KEY, type ThemeChoice } from "../../theme";
import { useEffect, useId, useRef, useState } from "preact/hooks";
import type { ComponentChildren } from "preact";
import type { ExecutorRow } from "../../../../src/api/read-model/types";
import { Pill } from "../../ds/Pill";
import { AgentMark } from "../../ds/AgentMark";
import { Button, ButtonLink, TextAction } from "../../ds/Button";
import { platform } from "../../platform";
import { openRemedyUrl } from "../../data/remedies";
import { browserNotificationPermission, requestBrowserNotificationPermission, showBrowserNotificationOffer, type BrowserPermission } from "../../data/service-notifier";
import { arkcliRefreshMessage, arkcliSignInRequired, type Account } from "../../model/accounts";
import type { ConfigData, StrategyRow } from "../../model/strategy";
import type { RoutingRules } from "../../model/executors";
import type { AgentPreview } from "../../model/settings";
import { consentAction, plannerAgent } from "../../model/settings";
import { Dialog, ErrorMessage, useTaskContext } from "../task-shared";
import type { BrowserApi } from "../../data/api";
import {
  Feedback,
  Field,
  ResourceState,
  Section,
  Segment,
  time,
  useOperation,
  useResource,
  words,
  SettingsPageContext,
  SettingsQueryContext,
  useSettingsStyles,
} from "./shared";
interface AssistantStatus { available: boolean; configured: boolean; account?: string; reason?: string }

export interface SettingsData {
  assistant?: AssistantStatus;
  config?: ConfigData;
  accounts?: Account[];
  routing?: RoutingRules;
  strategies?: StrategyRow[];
  notifications?: { level: string; sound: string };
  updates?: UpdateReport;
  /** The shell's own update state until the shell answers (ADR 0034). */
  appUpdate?: ShellAppUpdate;
}
/** The footer for pages whose changes reach routing; Overview, App preferences and Diagnostics have none. */
export function settingsNote(section: string | undefined): string | null {
  if (section === "machine") return "Task limits and launch settings apply on the next routing decision. Discovery changes apply right away.";
  return ["hosts", "dispatcher", "agents", "rules"].includes(section ?? "") ? "Changes apply on the next routing decision." : null;
}
/** Mount only the selected editor: inactive pages must not fetch or run effects. */
export function SettingsGeneral({
  section,
  initialData = {},
  query = { repo: null, scope: null },
  host,
  alias,
  agent,
  account,
}: {
  section?: string;
  initialData?: SettingsData;
  query?: RouteQuery;
  /** Add agent prefills this host; host detail shows this alias. */
  host?: string;
  alias?: string;
  /** Dispatcher › Agents opens this agent (runner id), or an account no agent uses. */
  agent?: string;
  account?: string;
}) {
  // Executors, Accounts and the Model matrix became Dispatcher › Agents; the router redirects their links.
  if (section === "executors" || section === "accounts" || section === "models") section = "agents";
  let content: ComponentChildren;
  switch (section) {
    case "planner":
      content = <PlannerPacing initialData={initialData.config} initialAccounts={initialData.accounts} />;
      break;
    case "agents":
      content = <LazyAgents agent={agent} account={account} initialAccounts={initialData.accounts} initialConfig={initialData.config} />;
      break;
    case "machine":
    case "hosts":
      if (alias) return <DensityContext.Provider value="settings"><HostDetail key={alias} alias={alias} /></DensityContext.Provider>;
      content = <MachineSection initialData={initialData.config} />;
      break;
    case "pairing":
      content = <PairingView />;
      break;
    case "add-executor":
      content = <AddExecutor host={host} />;
      break;
    case "dispatcher":
      content = <LazyDispatcher query={query} />;
      break;
    case "rules":
      content = <LazyDispatcher query={query} tab="rules" />;
      break;
    case "app":
    case "updates":
    case "notifications":
    case "appearance":
      content = <AppPreferences section={section} initialData={initialData} />;
      break;
    case "assistant":
      content = <LazyAssistantSettings />;
      break;
    case "diagnostics":
      content = <DiagnosticsSection />;
      break;
    default:
      content = <GeneralOverview query={query} initialData={initialData} />;
  }
  const note = settingsNote(section);
  return (
    <DensityContext.Provider value="settings">
      <SettingsPageContext.Provider
        value={section === "planner" ? "pacing" : section ? settingsPageId(section) : null}
      >
        <SettingsQueryContext.Provider value={query}>
        {isDispatcherTab(section) && <PageHead><DispatcherHead current={section} /></PageHead>}
        {section === "assistant" && <PageHead><header className="pc-settings-board__header"><h1>Assistant</h1><p>Ask questions about your tasks, dispatch and budgets from anywhere in the app. Choose where your questions are sent. Until then, the assistant button opens setup.</p></header></PageHead>}
        <Page width="full" className="u3-settings u3-settings-page">
          <div className="u3-general-sections">{content}</div>
          {note && <p className="u3-settings-note">{note}</p>}
        </Page>
        </SettingsQueryContext.Provider>
      </SettingsPageContext.Provider>
    </DensityContext.Provider>
  );
}

/** Readiness uses service facts only; missing capabilities do not become placeholder rows. */
function GeneralOverview({ query, initialData }: { query: RouteQuery; initialData: SettingsData }) {
  useSettingsStyles();
  const { state } = useTaskContext();
  const diagnostics = useDiagnosticsStatus(), refreshUsage = useOperation();
  const config = useResource<ConfigData>("config.get", {}, initialData.config);
  const snapshot = state.snapshot;
  const executors = snapshot?.executors;
  const stale = (e: ExecutorRow) => e.stale || snapshot?.accounts?.some(a => a.name === e.account && a.stale);
  const readiness = (e: ExecutorRow) => executorReadiness(e, snapshot!);
  // Readiness follows execution evidence, independently of whether a task is running.
  const ready = executors?.filter(e => ["Ready", "Ahead of pace", "Not tested"].includes(readiness(e).label)) ?? [];
  const needs = executors?.filter(e => ["down", "failing", "blocked"].includes(e.state)) ?? [];
  const active = snapshot?.strategies?.find(s => typeof s !== "string" && s.active);
  const setup = typeof active === "object" ? active : initialData.strategies?.find(s => s.active);
  const value = (key: string) => config.data?.keys[key]?.value;
  const href = (page: string) => withQuery(`#/settings/${page}`, query);
  // A shell with its own updater says whether the app needs an update; the service says only
  // whether a service adoption needs attention (ADR 0034).
  const update = updateIndicator(snapshot?.desktopUpdates, useShellAppUpdate(initialData.appUpdate));

  const checks: { account?: string; title: string; detail?: string; tooltip?: string; tone: "good" | "bad" | "warn" | "neutral"; page: string; link: string }[] = [];
  for (const e of executors ?? []) {
    const status = readiness(e);
    if (status.label !== "Ready") checks.push({ title: `${executorLabel(e.id)} · ${status.label}`, detail: status.reason, tone: status.tone === "info" ? "neutral" : status.tone, tooltip: status.tooltip, page: `agents?${new URLSearchParams({ agent: e.id })}`, link: e.stale ? "Refresh usage" : "Open agent", ...(e.stale ? {account:e.account} : {}) });
  }
  for (const account of snapshot?.accounts ?? []) {
    // Freshness comes from the account's one usage record (ADR 0030); the view says why a reading needs refreshing.
    if (account.usageState?.freshness === "historical" && !executors?.some(e => e.account === account.name && stale(e))) {
      const view = usageView(account.usageState, Date.now() / 1000);
      checks.push({ title: `${accountLabel(account)} usage reading is stale`, detail: view.freshness || undefined, tone: "warn", page: "agents", link: "Refresh usage", account: account.name });
    }
  }
  checks.push({title:diagnostics.checked ? "Diagnostics checked" : "Diagnostics not run yet",detail:diagnostics.checked ? `${diagnostics.issues} checks need attention` : "Check that your setup is connected",tone:diagnostics.checked && !diagnostics.issues ? "good" : "warn",page:"diagnostics",link:"Run checks"});
  if (snapshot?.planner && !snapshot.console) checks.push({title:"Planner connection not observed",detail:"Open a planner session to verify its hooks",tone:"neutral",page:"planner",link:"Budget & pacing"});
  if (snapshot?.console) checks.push({ title: "Planner connection observed", detail: `Last seen ${time(snapshot.console.heartbeatAt)}`, tone: "neutral", page: "agents", link: "Agents" });
  if (executors) checks.push({ title: `${ready.length} ${ready.length === 1 ? "executor" : "executors"} ready`, detail: ready.map(e => executorLabel(e.id)).join(", "), tone: ready.length ? "good" : "warn", page: "agents", link: "Agents" });
  if (setup) checks.push({ title: `Saved setup ${setup.name} is active`, detail: setup.summary, tone: "good", page: "dispatcher", link: "Dispatcher" });
  if (update) checks.push({ title: update.label, tone: update.tone === "bad" ? "bad" : "warn", page: "app", link: "App" });
  else if (initialData.updates?.available && initialData.updates.latest) checks.push({ title: `pacer ${initialData.updates.latest} is available`, detail: `You have ${initialData.updates.current}`, tone: "warn", page: "app", link: "App" });
  const tiles: { label: string; value: string; note?: string; page: string }[] = [];
  if (executors) tiles.push({ label: "Agents", value: `${snapshot?.planner ? `${executorLabel(snapshot.planner.agent)} plans · ` : ""}${executors.filter(e => e.rank !== "planner").length} executors`, note: ready.length ? `${ready.length} ready to take work` : "No executors ready", page: "agents" });
  if (setup) tiles.push({ label: "Dispatcher", value: `Saved setup ${setup.name}`, note: setup.summary, page: "dispatcher" });
  if (value("pacing.planner_reserve") != null) tiles.push({ label: "Budget", value: `${percentage(Number(value("pacing.planner_reserve")))} planner reserve`, note: [value("pacing.accounts") ? `${words(String(value("pacing.accounts")))} accounts` : "", value("pacing.fill_threshold") != null ? `move on at ${percentage(Number(value("pacing.fill_threshold")))}` : ""].filter(Boolean).join(" · "), page: "planner" });
  if (snapshot?.machine) tiles.push({ label: "Machines", value: machineHardCap(snapshot.machine) === null ? "No limit" : `${machineHardCap(snapshot.machine)} parallel`, note: snapshot.hosts ? `${snapshot.hosts.length} remote hosts` : undefined, page: "machine" });
  return <><PageHead><header className="pc-settings-board__header"><h1>Overview</h1><p>What pacer needs before it can dispatch freely.</p></header></PageHead>
  <div className="pc-settings-board pc-settings-board--overview">
    {executors && <Card tone="sunken"><div className="pc-readiness-summary">
      <div className="pc-readiness-summary__copy"><strong>{ready.length} of {executors.length} agents can take work. {needs.length} {needs.length === 1 ? "needs" : "need"} you.</strong>
        {needs.length > 0 && <p>{needs.map(e => `${executorLabel(e.id)}: ${readiness(e).reason}`).join(" · ")}</p>}
      </div><div className="pc-readiness-marks">{executors.map(e => <span key={e.id} className="pc-readiness-mark" title={`${executorLabel(e.id)} · ${readiness(e).label} · ${readiness(e).tooltip}`}><AgentMark agent={markAgent(e.id,e.account)} size={28}/><StatusDot tone={readiness(e).tone} label={`${executorLabel(e.id)}: ${readiness(e).label}`} paired="glyph"/></span>)}</div>
    </div></Card>}
    {checks.length > 0 && <section className="pc-settings-board__section" aria-labelledby="readiness-h"><h2 id="readiness-h" className="pc-settings-board__label">Readiness</h2><div className="pc-readiness-list">{checks.map((c, i) => <div key={i} className={`pc-readiness-row pc-readiness-row--${c.tone}`}><span className="pc-readiness-glyph" aria-hidden="true">{({good:"✓",bad:"✕",warn:"◐",neutral:"○"})[c.tone]}</span><span className="pc-readiness-row__copy" onKeyDown={c.tooltip ? containTooltipEscape : undefined}>{c.tooltip ? <Tooltip text={c.tooltip}><strong tabIndex={0}>{c.title}</strong></Tooltip> : <strong>{c.title}</strong>}{c.detail && <span className="pc-settings-board__caption">{c.detail}</span>}</span>{c.account ? <Button size="sm" busy={refreshUsage.busy} onClick={() => void refreshUsage.run("limits.refresh", {account:c.account})} disabled={!!refreshUsage.unavailable}>{c.link}</Button> : <TextAction href={href(c.page)}>{c.link}</TextAction>}</div>)}</div></section>}
    <Feedback action={refreshUsage}/>
    {tiles.length > 0 && <section className="pc-settings-board__section" aria-labelledby="setup-h"><h2 id="setup-h" className="pc-settings-board__label">Current setup</h2><div className="pc-settings-tiles">{tiles.map(t => <a key={t.label} className="pc-inline-link pc-settings-tile" href={href(t.page)}><span className="pc-settings-board__label">{t.label}</span><strong>{t.value}</strong>{t.note && <span className="pc-settings-board__caption">{t.note}</span>}</a>)}</div></section>}
  </div></>;
}

/** Updates, notifications and appearance share one page; their old deep links scroll to their section. */
function AppPreferences({ section, initialData }: { section: string; initialData: SettingsData }) {
  useEffect(() => {
    if (section === "app") return;
    // The shell focuses the main region after this effect, and sections above may still be loading:
    // keep the target aligned until it settles, the user scrolls, or two seconds pass.
    const target = () => document.getElementById(section);
    const align = () => target()?.scrollIntoView({ block: "start" });
    const frame = requestAnimationFrame(align);
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(align);
    const page = target()?.parentElement;
    if (page) observer?.observe(page);
    const stop = () => { observer?.disconnect(); cancelAnimationFrame(frame); };
    const timer = setTimeout(stop, 2000);
    const events = ["wheel", "touchstart", "keydown", "pointerdown"] as const;
    events.forEach(name => addEventListener(name, stop, { once: true, passive: true }));
    return () => { stop(); clearTimeout(timer); events.forEach(name => removeEventListener(name, stop)); };
  }, [section]);
  return (
    <>
    <PageHead><header className="pc-settings-board__header"><h1>App preferences</h1><p>How the app looks and talks to you. These stay on this device and never affect routing.</p></header></PageHead>
    <div className="pc-settings-board pc-settings-board--app">
      <AppearanceSection />
      <NotificationsSection initialData={initialData.notifications} />
      <WorkspacePreferences initialAssistant={initialData.assistant} />
      <UpdatesSection initialData={initialData.updates} initialConfig={initialData.config} />
      <PluginsSection />
    </div>
    </>
  );
}

/** Budget controls use only existing service operations; account readings supply all windows. */
export function PlannerPacing({ initialData, initialAccounts }: { initialData?: ConfigData; initialAccounts?: Account[] }) {
  const query = useResource("config.get", {}, initialData),
    accounts = useResource<Account[]>("account.list", {}, initialAccounts),
    { state, api } = useTaskContext();
  const [chosen, setChosen] = useState("");
  const reserveId = useId();
  const plannerSave = useRef<{resolve:(value:unknown)=>void;reject:(error:unknown)=>void}>();
  const closePlanner = () => { plannerSave.current?.resolve(false); plannerSave.current=undefined; setChosen(""); };
  const paceClock = useResource<{ calendarPace: boolean }>("routing.status");
  const config = query.data, planner = state.snapshot?.planner,
    value = (key: string) => String(config?.keys[key]?.value ?? "");
  const agent = planner?.agent ?? plannerAgent(value("planner")), name = executorLabel(agent);
  const modes = ["emergency", "strict", "normal", "relaxed"];
  const mode = planner?.mode;
  const actualMode = planner?.modeHeldUntil != null ? mode ?? "" : "auto";
  const delta = planner?.usedPct != null && planner.pacePct != null ? Math.round(planner.usedPct - planner.pacePct) : null;
  const modeCopy = mode === "relaxed" ? "so it may do small edits itself." : mode === "normal" ? "so it delegates substantial work." : mode === "strict" ? "so it delegates everything." : mode === "emergency" ? "so it reserves quota for planning and review." : "";
  const sentence = planner?.stale ? `${name} has a stale usage reading.` : delta !== null
    ? `${name} is ${delta === 0 ? "on pace" : `${Math.abs(delta)} points ${delta < 0 ? "under" : "ahead of"} pace`}${modeCopy ? `, ${modeCopy}` : "."}`
    : planner?.advice;
  const summary = state.snapshot?.accounts ?? [];
  const now = state.snapshot?.at ?? Date.now() / 1000;
  const plannerRecord = planner?.usageState, plannerView = usageView(plannerRecord, now);
  // Every account's one record lists its measured windows; reactive and unmetered records have none and say why.
  const windows = (accounts.data ?? []).flatMap(account => {
    const record = account.usageState ?? summary.find(row => row.name === account.name)?.usageState;
    const view = usageView(record, now);
    // A record without a window list shows its own figure through the view: a limit is "Out of quota", never a percent.
    const rows = record?.windows.length ? record.windows.map(window => ({ window, fromFigure: false }))
      : [{ window: { name: record?.figure?.window ?? "unknown", usedPct: record?.figure?.usedPct ?? null, resetsAt: record?.figure?.resetsAt ?? null, lengthS: 0, paced: false, stale: record?.freshness === "historical", verdict: record?.verdict ?? "UNKNOWN" }, fromFigure: true }];
    return rows.map(({ window, fromFigure }) => {
      const stale = record?.freshness === "historical" || window.stale === true;
      const figure = fromFigure || (record?.limit && window.name === "limit") ? view.figure : window.usedPct == null ? "Usage unknown" : `${Math.round(window.usedPct)}%`;
      const note = fromFigure && window.usedPct == null ? view.figure === "Usage unknown" ? "Usage unknown · No usage reported" : `${view.figure} · no quota windows reported`
        : stale ? [window.usedPct == null ? null : figure, record?.freshness === "historical" ? view.freshness || "Historical usage · refresh to use" : "Historical usage · refresh to use"].filter(Boolean).join(" · ")
        : [figure, window.pace != null ? `pace ${Math.round(window.pace)}%` : null, window.verdict === "AHEAD" ? "ahead of pace" : null].filter(Boolean).join(" · ");
      return { account, window, view, stale, note };
    });
  });
  return <><PageHead><header className="pc-settings-board__header"><h1>Budget &amp; pacing</h1><p>How much of each subscription pacer may use, and how fast. Changes apply to the next decision.</p></header></PageHead>
  <div id="pacing" className="pc-settings-board pc-settings-board--budget">
    {planner && <Card tone="sunken"><div className="pc-budget-summary">
      <div className="pc-budget-summary__copy">
        <div className="pc-budget-identity"><AgentMark agent={agent} size={20}/><b>{name}</b><Pill tone="info">Planner</Pill>{mode && <Pill tone={mode === "relaxed" ? "good" : mode === "strict" ? "warn" : mode === "emergency" ? "bad" : "neutral"}>{modeWords(mode)} mode</Pill>}</div>
        {sentence && <strong className="pc-budget-sentence">{sentence}</strong>}
        <UsageMeter used={plannerView.meter} pace={planner?.pacePct ?? null} tone={plannerView.tone} size="bar" label={`${name} ${planner?.window ?? "budget"} usage`} stale={plannerRecord?.freshness === "historical"} text="none"/>
        <span className="pc-settings-board__caption">{[plannerView.meter !== null ? (plannerRecord ? plannerView.summaryUsed : `${plannerView.figure}${plannerView.window ? ` of ${plannerView.window}` : ""} used`) : plannerView.figure, planner?.pacePct != null ? `pace ${percentage(planner.pacePct)}` : null, value("pacing.planner_reserve") ? `${percentage(Number(value("pacing.planner_reserve")))} kept for planning and review` : null, captionReset(plannerView.reset)].filter(Boolean).join(" · ")}</span>
      </div>
      <div className="pc-budget-modes" role="img" aria-label={`Pace modes: Emergency, Strict, Normal, Relaxed; ${mode && modes.includes(mode) ? `${modeWords(mode)} is active` : "active mode unavailable"}`}>
        <span className="pc-settings-board__label">Mode is set by pace</span>
        <div className="pc-budget-modes__bar">{modes.map(m => <span key={m} className={`pc-budget-mode pc-budget-mode--${m}${mode === m ? " pc-budget-mode--active" : ""}`}><span className="pc-budget-mode__fill"/><span>{modeWords(m)}</span></span>)}</div>
        <span className="pc-settings-board__caption">Strict delegates everything; relaxed lets the planner do small work when it has quota to spare.</span>
      </div>
    </div></Card>}
    <ResourceState resource={query}>{config && <>
      <section className="pc-preferences-section" aria-labelledby="budget-planner-h"><h2 id="budget-planner-h" className="pc-settings-board__label">Planner</h2>
        <SettingRow controlId={reserveId} headingLevel={3} variant="budget" label="Keep back for planning and review" description="The planner never delegates this share away. Raise it if reviews get cut short.">
          <ImmediateSetting value={value("pacing.planner_reserve")} operation={value => ({op:"config.set",params:{key:"pacing.planner_reserve",value:Number(value)}})} onSaved={query.reload}>{(value, change, busy) => <div className="pc-budget-reserve"><ReleaseRange id={reserveId} aria-label="Keep back for planning and review" min="0" max="50" step="5" value={value} disabled={busy} onCommit={change}/><output>{percentage(Number(value))}</output><span className="pc-settings-board__caption">0–50%</span></div>}</ImmediateSetting>
        </SettingRow>
        <SettingRow headingLevel={3} variant="budget" label="Mode" description="Automatic follows the pace above. Hold keeps one mode until you release it or the planner window resets.">
          <ImmediateSetting value={actualMode} operation={next => ({op:next === "auto" ? "mode.release" : "mode.hold",params:next === "auto" ? {} : {mode:next}})}>{(value, change, busy) => <Segment variant="board" label="Mode" value={value} disabled={busy} options={[{value:"auto",label:"Automatic"},{value:"strict",label:"Hold strict"},{value:"relaxed",label:"Hold relaxed"}]} onChange={change}/>}</ImmediateSetting>
          {mode && <span className="pc-settings-board__caption">Now: {modeWords(mode).toLowerCase()}{planner?.modeHeldUntil != null ? `, held until ${time(planner.modeHeldUntil)}` : ""}.</span>}
        </SettingRow>
        <SettingRow headingLevel={3} variant="budget" label="Planner" description="Who plans and reviews. Changing it rewires that agent's hooks and status line.">
          <div className="pc-budget-planner">
            <ImmediateSave value={value("planner")} save={next => new Promise((resolve,reject) => {plannerSave.current={resolve,reject};setChosen(next);})}>{(current, change, busy) => <ChoicePicker sizing="content" aria-label="Planner" value={current} placeholder="Choose a planner" disabled={busy} options={config.planners.map(planner => ({value:planner,agent:planner,label:executorLabel(planner)}))} onValueChange={change}/>}</ImmediateSave>
            <Button size="sm" disabled={!value("planner")} onClick={() => setChosen(value("planner"))}>Review integration changes</Button>
          </div>
        </SettingRow>
        <SettingRow headingLevel={3} variant="budget" label="Pace clock" description="How pacer spreads a weekly budget over time. Set automatically.">
          <ResourceState resource={paceClock}><div className="pc-budget-clock">
            <b>{paceClock.data?.calendarPace ? "Calendar time" : "Your working hours"}</b>
            <span className="pc-settings-board__caption">{paceClock.data?.calendarPace ? "Not enough activity history yet." : `Learned from activity${planner?.activeHoursLeft != null ? `: about ${Math.round(planner.activeHoursLeft)} active hours left in this budget window` : "."}`}</span>
          </div></ResourceState>
        </SettingRow>
      </section>
      <section className="pc-preferences-section" aria-labelledby="budget-executors-h"><h2 id="budget-executors-h" className="pc-settings-board__label">Executors</h2>
        <SettingRow headingLevel={3} variant="budget" label="Pacing policy" description="How work spreads across executors that may take it.">
          <ImmediateSetting value={value("pacing.policy")} operation={value => ({op:"config.set",params:{key:"pacing.policy",value}})} onSaved={query.reload}>{(current, change, busy) => <Segment variant="board" label="Pacing policy" value={current} disabled={busy} onChange={change} options={[{ value: "priority", label: "Priority" }, { value: "even", label: "Even" }, { value: "burn-before-reset", label: "Burn before reset" }, { value: "cheapest-first", label: "Cheapest first" }]}/>}</ImmediateSetting>
          <span className="pc-settings-board__caption">Priority uses the order on the Agents page and skips one only when it is out of quota or ahead of pace. Readings older than <b>24 hours</b> count as unknown.</span>
        </SettingRow>
      </section>
    </>}</ResourceState>
    <section className="pc-settings-board__section" aria-labelledby="budget-windows-h"><h2 id="budget-windows-h" className="pc-settings-board__label">Budget windows</h2>
      <ResourceState resource={accounts}>{windows.length ? <div className="pc-budget-windows">{windows.map(({ account, window, view, stale, note }) => {
        const label = windowWords(window.name), reset = window.resetsAt == null ? "" : resetWords(window.resetsAt, now);
        return <div className="pc-budget-window" key={`${account.name}:${window.name}`}>
        <span className="pc-budget-identity"><AgentMark agent={markAgent(account.runners?.[0] ?? account.kind,account.name)} size={20}/><b>{accountLabel(account)}</b></span>
        <span className="pc-settings-board__caption">{window.name === "unknown" ? "No reading" : label.charAt(0).toUpperCase() + label.slice(1)}</span>
        <span className="pc-budget-window__usage"><UsageMeter used={stale ? null : window.usedPct} pace={stale ? null : window.pace ?? null} tone={toneFor(window.verdict)} size="row" label={`${accountLabel(account)} ${label} usage`} stale={stale} text="none"/><span className="pc-settings-board__caption">{note}</span></span>
        <span className="pc-settings-board__caption">{reset.replace(/^resets /, "")}</span>
      </div>;
      })}</div> : <span className="pc-settings-board__caption">No budget windows reported.</span>}</ResourceState>
    </section>
    {chosen && <PlannerConsent planner={chosen} close={closePlanner} done={query.reload} immediate={plannerSave.current ? async request => {
      try {await api.call(request.op,request.params); plannerSave.current?.resolve(true);}
      catch(error) {plannerSave.current?.reject(error);}
      finally {plannerSave.current=undefined;setChosen("");query.reload();}
    } : undefined}/>}
  </div></>;
}

function PlannerConsent({
  planner,
  close,
  done,
  immediate,
}: {
  planner: string;
  close: () => void;
  done: () => void;
  immediate?: (request: {op:string;params:unknown}) => Promise<void>;
}) {
  const [saving,setSaving] = useState(false);
  const agent = plannerAgent(planner),
    query = useResource<AgentPreview>("agent.preview", { agent }),
    action = useOperation(done);
  const save = (integrations: "install" | "skip") => {
    const op = consentAction(query.data, planner, integrations);
    if (immediate) { setSaving(true); void immediate(op).finally(() => setSaving(false)); }
    else void action.run(op.op, op.params, close);
  };
  return (
    <Dialog title="Planner integration changes" close={() => {if(!saving && !action.busy) close();}} showClose={!saving && !action.busy}>
      <div className="u3-settings">
        <p>
          Review the files pacer will change before connecting this planner.
        </p>
        <ResourceState resource={query}>
          {query.data && (
            <>
              <ul>
                {query.data.files.map((file) => (
                  <li key={file}>
                    <SettingsPath path={file}/>
                  </li>
                ))}
              </ul>
              <p>
                You can disconnect this planner integration later from Budget & pacing.
              </p>
              <p>
                Change and connect removes the previous planner’s integration.
                Change only keeps its existing hooks.
              </p>
              <div className="u3-actions">
                <Button disabled={action.busy||saving} onClick={() => save("install")}>
                  Change and connect
                </Button>
                <Button disabled={action.busy||saving} onClick={() => save("skip")}>
                  Change only
                </Button>
                <Button
                  disabled={!!action.unavailable || (action.busy||saving)}
                  onClick={() =>
                    void action.run(
                      "agent.connect",
                      { agent, consent: true },
                      done,
                    )
                  }
                >
                  Connect {executorLabel(agent)}
                </Button>
              </div>
            </>
          )}
        </ResourceState>
        <Feedback action={action} />
      </div>
    </Dialog>
  );
}
const SOUND_OPTIONS = notificationSoundOptions();
export function NotificationsSection({
  initialData,
}: {
  initialData?: { level: string; sound: string };
}) {
  const { api } = useTaskContext();
  const query = useResource("notifications.get", {}, initialData);
  const health = useResource<NotificationCheck | undefined>("notifications.health", {});
  const check = health.data;
  const caption = notificationCaption(check);
  const remedy = check?.remedy;
  // On macOS, Send test sits beside the sound picker; a permission remedy stays
  // with the Desktop banners status it fixes.
  const testBesidePicker = platform.macos && check?.level === "ok" && !remedy;
  return (
    <section id="notifications" className="pc-preferences-section" aria-labelledby="notifications-h">
      <h2 id="notifications-h" className="pc-settings-board__label">Notifications</h2>
      <ResourceState resource={query}>
        <SettingRow variant="board" label="Notify me about" description="Important: failures, stuck tasks and results waiting for review.">
          <ImmediateSetting value={query.data?.level ?? ""} operation={level => ({op:"notifications.set",params:{level}})} onSaved={query.reload}>{(value, change, busy) => <Segment
            variant="board" label="Notify me about"
            value={value}
            disabled={busy}
            options={[
              { value: "off", label: "Nothing" },
              { value: "important", label: "Important" },
              { value: "all", label: "Everything" },
            ]}
            onChange={change}
          />}</ImmediateSetting>
        </SettingRow>
        {platform.macos && (
          <SettingRow variant="board" label="Notification sound" description="Sound played when a banner appears.">
            <Cluster>
              <ImmediateSetting value={query.data?.sound ?? "pacer"} operation={sound => ({op:"notifications.set",params:{sound}})} onSaved={query.reload}>{(value, change, busy) => <ChoicePicker
                aria-label="Notification sound"
                value={value}
                disabled={busy}
                options={SOUND_OPTIONS}
                onValueChange={change}
              />}</ImmediateSetting>
              {testBesidePicker && <BannerAction api={api} reload={health.reload} level="ok" />}
            </Cluster>
          </SettingRow>
        )}
        {platform.desktop && (
          <ResourceState resource={health}>
            <DesktopBanners
              reload={health.reload}
              level={check?.level}
              caption={caption}
              remedy={remedy}
              api={api}
              action={!testBesidePicker}
            />
          </ResourceState>
        )}
        <BrowserNotificationOffer level={query.data?.level ?? ""} />
      </ResourceState>
    </section>
  );
}

interface NotificationCheck {
  level: string;
  detail: string;
  tested_at?: number;
  remedy?: { label?: string; op?: string; params?: Record<string, unknown>; url?: string; caption?: string };
}

export function DesktopBanners({
  api,
  reload,
  level,
  caption,
  remedy,
  refetchDelay = 3000,
  action = true,
}: {
  api: Pick<BrowserApi, "call">;
  reload: () => void;
  level?: string;
  caption: string;
  remedy?: { label?: string; op?: string; params?: Record<string, unknown>; url?: string };
  /** After Send test, caption refresh; injectable so tests avoid real waits. */
  refetchDelay?: number;
  /** False when Send test sits beside the macOS sound picker instead, so it is offered once. */
  action?: boolean;
}) {
  return <SettingRow variant="board" label="Desktop banners" description={<span role="status" aria-live="polite">{caption}</span>}>
    {action ? <BannerAction api={api} reload={reload} level={level} remedy={remedy} refetchDelay={refetchDelay} /> : null}
  </SettingRow>;
}

/**
 * The banner check's one action: its remedy when banners are not allowed, or
 * Send test (a real banner with the chosen sound) when the check is ok. Each
 * action refetches the health read so the Desktop banners caption follows.
 */
export function BannerAction({
  api,
  reload,
  level,
  remedy,
  refetchDelay = 3000,
}: {
  api: Pick<BrowserApi, "call">;
  reload: () => void;
  level?: string;
  remedy?: { label?: string; op?: string; params?: Record<string, unknown>; url?: string };
  refetchDelay?: number;
}) {
  const [busy, setBusy] = useState(false);
  const [callError, setCallError] = useState<unknown>();
  const [progress, setProgress] = useState<string>();
  const refetchTimer = useRef<number>();
  useEffect(() => () => { if (refetchTimer.current) window.clearTimeout(refetchTimer.current); }, []);
  /** Run one action, refetch the health read so the caption follows, and keep focus on the button while in flight. */
  const run = async (action: () => void | Promise<void>, progressText?: string) => {
    if (busy) return;
    setBusy(true); setCallError(undefined); setProgress(progressText);
    try {
      await action();
      reload();
    } catch (failure) {
      setCallError(failure);
    } finally {
      setBusy(false); setProgress(undefined);
    }
  };
  // "Send test" is offered only when the check is ok; every other state shows the caption only.
  const showSend = level === "ok";
  return <>
    {remedy ? (
      <Button size="sm" aria-disabled={busy || undefined} onClick={() => void run(async () => {
        if (remedy.url) await openRemedyUrl(remedy.url, platform);
        else if (remedy.op) await api.call(remedy.op, remedy.params ?? {});
      }, remedy.op === "notifications.request" ? "Answer the macOS prompt…" : undefined)}>{remedy.label}</Button>
    ) : showSend ? (
      <Button size="sm" aria-disabled={busy || undefined} onClick={() => void run(async () => {
        await api.call("notifications.test", {});
        // The ack arrives a few seconds later; refetch once more so the caption reads "test delivered".
        // The timer is cleared on unmount so a leaving row never refetches behind it.
        if (refetchTimer.current) window.clearTimeout(refetchTimer.current);
        const timer = window.setTimeout(reload, refetchDelay);
        refetchTimer.current = timer;
      }, "Sending test banner…")}>Send test</Button>
    ) : null}
    {progress && <span role="status" aria-live="polite" className="pc-diagnostic-caption">{progress}</span>}
    {callError && <ErrorMessage error={callError}/>}
  </>;
}

export function notificationCaption(
  check: NotificationCheck | undefined,
  now = Date.now(),
): string {
  if (!check) return "Checking…";
  const { level, detail, remedy } = check;
  if (level === "warn" || level === "fail") {
    if (remedy?.op === "notifications.request") return "Not asked yet";
    if (remedy?.url?.startsWith("x-apple.systempreferences:com.apple.Notifications-Settings")) {
      if (remedy?.caption?.startsWith("Turn on Allow")) return "Blocked in System Settings";
      return "Notifications arrive quietly, without banners";
    }
    if (remedy?.op === "notifications.test") {
      if (/^The banner was rejected/i.test(detail ?? "")) return detail ?? "";
      return "The desktop didn't confirm the test notification";
    }
    return detail ?? "";
  }
  if (level === "info") return detail ?? "";
  // ok: format the structured tested_at with the shared relative-time helper (no regex on detail).
  if (check.tested_at != null) return `Allowed · test delivered ${ago(check.tested_at, now / 1000)}`;
  if (/not tested/i.test(detail ?? "")) return "Allowed · not tested yet";
  return (detail ?? "").replace(/^Banners allowed/i, "Allowed");
}
function BrowserNotificationOffer({ level }: { level: string }) {
  const [permission, setPermission] = useState<BrowserPermission>(browserNotificationPermission);
  const [asked, setAsked] = useState(false);
  const askedRef = useRef(false);
  if (asked || !showBrowserNotificationOffer(level, platform.desktop, permission)) return null;
  return (
    <SettingRow variant="board" label="Browser notifications" description="This browser shows them after you allow it.">
      <Button size="sm" onClick={() => {
        if (askedRef.current) return;
        askedRef.current = true;
        setAsked(true);
        void requestBrowserNotificationPermission().then(next => setPermission(next));
      }}>Allow browser notifications</Button>
    </SettingRow>
  );
}
function AppearanceSection() {
  const [density, setDensity] = useState(savedDensity);
  const [theme, setTheme] = useState(() => {
      try {
        const saved = localStorage.getItem("pacer.theme");
        return saved && ["system", "light", "dark"].includes(saved)
          ? saved
          : "system";
      } catch {
        return "system";
      }
    });
  useEffect(() => {
    if (theme === "system") delete document.documentElement.dataset.theme;
    else document.documentElement.dataset.theme = theme;
  }, [theme]);
  useEffect(() => {
    const sync = () => { try { setTheme(localStorage.getItem(THEME_KEY) ?? "system"); setDensity(savedDensity()); } catch { /* device storage unavailable */ } };
    window.addEventListener("storage", sync);
    return () => window.removeEventListener("storage", sync);
  }, []);
  return (
    <section id="appearance" className="pc-preferences-section" aria-labelledby="look-h">
      <h2 id="look-h" className="pc-settings-board__label">Look</h2>
      <SettingRow variant="board" label="Theme" description="System follows macOS.">
      <ImmediateSave value={theme} save={value => { localStorage.setItem(THEME_KEY,value); setTheme(value); applyTheme(value as ThemeChoice); }}>{(value, change, busy) => <Segment
        variant="board" label="Theme"
        value={value} disabled={busy}
        options={["system", "light", "dark"].map((value) => ({
          value,
          label: value[0]!.toUpperCase() + value.slice(1),
        }))}
        onChange={change}
      />}</ImmediateSave>
      </SettingRow>
      <SettingRow variant="board" label="Density" description="Comfortable uses 32px controls. Compact fits more rows on screen with 28px controls.">
        <ImmediateSave value={density} save={choice => { localStorage.setItem(DENSITY_KEY,choice); setDensity(choice); applyDensity(choice); window.dispatchEvent(new CustomEvent("pacer:density", {detail:choice})); }}>{(value, change, busy) => <Segment variant="board" label="Density" value={value} disabled={busy} options={[{value:"compact",label:"Compact"},{value:"normal",label:"Comfortable"}]} onChange={value => change(value === "compact" ? "compact" : "normal")}/>}</ImmediateSave>
      </SettingRow>
    </section>
  );
}

/** Assistant availability is supplied by the service. */
function WorkspacePreferences({ initialAssistant }: { initialAssistant?: AssistantStatus }) {
  const assistant = useResource<AssistantStatus>("assistant.status", {}, initialAssistant);
  const status = assistant.data;
  const [preferences, setPreferences] = useState(assistantPreferences);
  useEffect(() => watchAssistantPreferences(() => setPreferences(assistantPreferences())), []);
  return <section className="pc-preferences-section" aria-labelledby="workspace-h">
    <h2 id="workspace-h" className="pc-settings-board__label">Workspace</h2>
    <SettingRow variant="board" label="Assistant" description="Open with ⌘J from anywhere. Runs on one endpoint account you choose; until then the button opens the setup.">
      <div className="pc-assistant-preferences"><ImmediateSave value={preferences.showButton} save={value => setAssistantPreferences({ showButton: value }, true)}>{(value, change, busy) => <Switch size="sm" label="Show the button" aria-label="Show assistant button" checked={value} disabled={busy} onChange={event => change(event.currentTarget.checked)} />}</ImmediateSave>
      <ImmediateSave value={preferences.stillAurora} save={value => setAssistantPreferences({ stillAurora: value }, true)}>{(value, change, busy) => <Switch size="sm" label="Still aurora" aria-label="Reduce assistant motion" checked={value} disabled={busy} onChange={event => change(event.currentTarget.checked)} />}</ImmediateSave></div>
      <ResourceState resource={assistant}>{status && <span role="status">{status.available ? "Available" : status.configured ? "Unavailable" : "Not configured"}{status.account ? ` · ${status.account}` : ""}{status.reason ? ` · ${status.reason}` : ""}</span>}</ResourceState>
      <TextAction href="#/settings/assistant">Choose account and limits</TextAction>
    </SettingRow>
  </section>;
}
