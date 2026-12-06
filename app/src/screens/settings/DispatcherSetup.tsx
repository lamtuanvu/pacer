import { markAgent } from "../../../../src/view-model/agents";
import { executorReadiness } from "../../../../src/view-model/capacity";
import { executorLabel, paceStatus } from "../../../../src/view-model/words";
import type { ComponentChildren } from "preact";
import { useContext, useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { ButtonLink, TextAction, Button } from "../../ds/Button";
import { ChoicePicker } from "../../ds/ChoicePicker";
import { AgentMark } from "../../ds/AgentMark";
import { Card, RadioChoices } from "../../ds/Patterns";
import { hrefFor, routes } from "../../router";
import { Tooltip } from "../../ds/Tooltip";
import { Pill } from "../../ds/Pill";
import { useUniqueId } from "../../ds/useUniqueId";
import { UsageMeter } from "../../ds/UsageMeter";
import { FrameSlot, useFrame } from "../../shell/slots";
import { DispatcherProfiles, SaveProfileDialog } from "./DispatcherProfiles";
import type { ConfigData } from "../../model/strategy";
import { SaveBar } from "../../ds/SaveBar";
import { SectionHeading } from "../../ds/SectionHeading";
import { SortableList, useFocusAfterRender, useStableKeys } from "../../ds/SortableList";
import type { Rule } from "../../model/executors";
import type { SortableItem } from "../../ds/SortableList";
import type { ProjectStrategyView } from "../../model/project-strategies";
import { defaultRuleIndex, listAvailability, listWarnings, POLICY_COPY, POLICY_LABELS, repositoryGroups, rulesSummary, stepName, type HubAgent } from "../../model/dispatcher-hub";
import { useActions } from "../../data/action-context";
import { countSetupChanges, discardSetup, eligibilityChanges, ladderChanges, orderChanges, ruleChanges, PartialSaveError, reconcileSetup, saveSetup, strategyDraft, type EligibilityDraft, type SetupDraft, type StrategyDraft } from "../../model/dispatcher-setup";
import { ErrorMessage, useTaskContext } from "../task-shared";
import { DispatcherLadderFields, DispatcherReadError, DispatcherPreviewForm, ListField, type DispatcherConfigView } from "./Dispatcher";
import { useDispatcherStyles } from "./dispatcher-styles";
import { Section, SettingsQueryContext, useResource, containTooltipEscape, useScoped } from "./shared";

export type EligibilitySource =
  | { kind: "global"; rules: Rule[]; available: string[] }
  | { kind: "project"; repo: string; repoLabel: string; view: ProjectStrategyView };

const ruleTitle = (rule: Rule) => rule.kinds ? (rule.kinds.length ? `Task kinds: ${rule.kinds.join(", ")}` : "New task-kind list") : "Default list";
const splitKinds = (value: string) => value.split(",").map(kind => kind.trim()).filter(Boolean);
const reconnect = "Reconnect to save. Your changes stay here.";

const buttons = (root: Element | null | undefined, selector: string) => [...(root?.querySelectorAll<HTMLButtonElement>(selector) ?? [])].filter(button => !button.disabled && !button.closest("[hidden]"));
/** Agents as the snapshot describes them, with the shared readiness vocabulary (UI-10). */
function useHubAgents(): HubAgent[] {
  const { state } = useTaskContext(), snapshot = state.snapshot;
  return (snapshot?.executors ?? []).map(row => ({ runner: row.id, name: executorLabel(row.id), reference: `${row.agent}#${row.account}@${row.host ?? "local"}`, failedTest: row.lastCheck?.passed === false, readiness: executorReadiness(row, snapshot!) }));
}

/** An ordered agent list with its unlisted agents in a compact footer. */
function OrderWithPool({ label, title, items, onChange, pool, empty, disabled }: { label: string; title?: string; items: (SortableItem & { id?: string })[]; onChange: (keys: string[]) => void; pool: { key: string; label: string; id?: string }[]; empty: string; disabled: boolean }) {
  const { state } = useTaskContext();
  const scoped = useScoped();
  const keys = items.map(item => item.key), group = useRef<HTMLDivElement>(null), focusAfter = useFocusAfterRender();
  const snapshot = state.snapshot;
  const metadataById = new Map((snapshot?.executors ?? []).map(runner => [runner.id, { runner, status: executorReadiness(runner, snapshot!) }]));
  const metadata = (id: string) => metadataById.get(id) ?? { runner: undefined, status: undefined };
  const [showAll, setShowAll] = useState(false);
  const detailsId = useUniqueId();
  const entries = pool.map(item => {
    const { runner, status } = metadata(item.id ?? item.key);
    const off = status?.availability === "off";
    const failing = !off && runner?.lastCheck?.passed === false;
    const needsFix = failing || status?.needsFix;
    return { ...item, runner, status, off, failing, needsFix, ready: !needsFix && status?.availability === "takes" };
  });
  const off = entries.filter(item => item.off).length, failing = entries.filter(item => item.failing).length;
  const ready = entries.filter(item => item.ready);
  const other = entries.length - off - failing - ready.length;
  const addButton = (item: typeof entries[number]) => <Button size="sm" variant="ghost" data-pool-add="" aria-label={`Add ${item.label}`} disabled={disabled} onClick={event => {
    const index = buttons(group.current, "[data-pool-add]").indexOf(event.currentTarget);
    focusAfter(() => {
      const remaining = buttons(group.current, "[data-pool-add]");
      return remaining[Math.min(index, remaining.length - 1)] ?? buttons(group.current, "button")[0] ?? group.current;
    });
    onChange([...keys, item.key]);
  }}>Add</Button>;
  const setupLink = <TextAction size="caption" href={scoped(hrefFor(routes.addExecutor()))}>Add an agent</TextAction>;
  return <div className="dispatcher-order-container">
    {title && <SectionHeading as="h3">{title}</SectionHeading>}
    <div className="pc-routing-order">
      <SortableList layout="executor" iconControls label={`${label}, in priority order`} disabled={disabled} items={items.map((item, index) => {
        const { runner, status } = metadata(item.id ?? item.key);
        const name = executorLabel(item.id ?? item.key);
        return { ...item, displayLabel: status?.availability === "off" ? <del>{name}</del> : name,
          leading: <><span className="pc-executor-rank">{index + 1}</span><AgentMark agent={markAgent(runner?.id ?? item.id ?? item.key, runner?.account)} size={24} labelled={false} /></>,
          detail: <>{runner && <span className="pc-executor-caption">{runner.rank === "planner" ? "Planner · eligible only for the model-tier fallback" : `${runner.account} · ${runner.host ?? "This machine"}`}</span>}{item.detail}</>,
          trailing: status ? <span className="pc-executor-state" onKeyDown={containTooltipEscape}><Tooltip text={`${status.reason}. ${status.tooltip}`}><span tabIndex={0}><Pill tone={status.tone}>{status.label}</Pill></span></Tooltip></span> : <Pill>Unknown</Pill> };
      })} onReorder={onChange} onRemove={key => { if (keys.length === 1) focusAfter(() => buttons(group.current, "button")[0] ?? group.current); onChange(keys.filter(item => item !== key)); }} />
      {!items.length && <p className="pc-routing-order__empty">{empty}</p>}
      <div ref={group} role="group" aria-label={`Add to ${label}`} tabIndex={-1} data-executor-pool="">
        <div className="pc-routing-pool-line">
          <SectionHeading as="h3">Not listed</SectionHeading>
          {entries.length ? <>
            {!showAll && ready.map(item => <span key={item.key} className="pc-routing-pool-agent">{item.label}{addButton(item)}</span>)}
            <span className="pc-routing-pool-count">{off} switched off · {failing} failing{other > 0 && ` · ${other} other`}</span>
            <Button variant="quiet" size="sm" aria-expanded={showAll} aria-controls={detailsId} onClick={() => setShowAll(!showAll)}>{showAll ? "Hide" : "Show"}</Button>
          </> : <><span>Every agent is in the list.</span>{setupLink}</>}
        </div>
        {entries.length > 0 && <div id={detailsId} hidden={!showAll} className="pc-routing-pool-details">
          <ul>{entries.map(item => <li key={item.key}>
            <AgentMark agent={markAgent(item.id ?? item.key, item.runner?.account)} size={20} labelled={false} />
            <strong>{item.label}</strong>
            <span className="pc-executor-caption">{item.failing ? "Last test task failed" : item.status?.reason ?? "Refresh to confirm availability"}</span>
            {item.needsFix ? <TextAction size="caption" href={scoped(hrefFor(routes.agents(item.id ?? item.key)))} aria-label={`Fix ${item.label}`}>Fix</TextAction> : addButton(item)}
          </li>)}</ul>
          {setupLink}
        </div>}
      </div>
    </div>
  </div>;
}

const kindLabel = (rule: Rule) => rule.kinds?.length ? rule.kinds.join(", ") : "New list";
/** The kind rules (routing keeps the default list last); the default rule stays where it is. */
const withKindRules = (rules: readonly Rule[], kindRules: readonly Rule[]) => [...kindRules, ...rules.filter(rule => !rule.kinds)];

/** Dispatcher › Who can run what › Default list: the rule without task kinds. */
function DefaultList({ rules, saved, available, disabled, onChange }: { saved: string[]; rules: Rule[]; available: string[]; disabled: boolean; onChange: (rules: Rule[]) => void }) {
  const at = defaultRuleIndex(rules), rule = rules[at];
  if (!rule) return <p>No default list is configured.</p>;
  return <OrderWithPool label="Default list" disabled={disabled} empty="Add at least one agent to the default list."
    items={rule.executors.map((id, index) => ({ key: id, label: executorLabel(id), detail: saved.indexOf(id) === index ? undefined : <Pill>{saved.includes(id) ? "Moved" : "Added"} · not saved</Pill> }))} onChange={executors => onChange(rules.map((item, index) => index === at ? { ...item, executors } : item))}
    pool={available.filter(id => !rule.executors.includes(id)).map(id => ({ key: id, label: executorLabel(id) }))} />;
}

function AgentChain({ ids, agents, statuses = false }: { ids: string[]; agents: HubAgent[]; statuses?: boolean }) {
  return <ol className="pc-hub-repo__list">{ids.map((id, index) => {
    const agent = agents.find(a => a.runner === id), status = agent?.readiness;
    return <li key={id}><span className="pc-executor-rank">{index + 1}</span><AgentMark agent={markAgent(id)} size={16} labelled={false} />
      {status?.availability === "off" ? <del>{executorLabel(id)}</del> : executorLabel(id)}
      {statuses && <Pill tone={status?.tone as Parameters<typeof Pill>[0]["tone"]}>{status?.label ?? "Unknown"}</Pill>}</li>;
  })}</ol>;
}

function KindRules({ rules: all, available, disabled, onChange, planner, onNoMatch }: { rules: Rule[]; available: string[]; disabled: boolean; onChange: (rules: Rule[]) => void; planner?: string | null; onNoMatch: string }) {
  const rules = all.filter(rule => rule.kinds), agents = useHubAgents();
  const root = useRef<HTMLDivElement>(null), keys = useStableKeys(rules.length), focus = useFocusAfterRender();
  const [open, setOpen] = useState<number | null>(null);
  const change = (next: Rule[]) => onChange(withKindRules(all, next));
  const patch = (at: number, value: Rule) => change(rules.map((rule, i) => at === i ? value : rule));
  const add = () => {
    setOpen(rules.length);
    const defaults = all.find(rule => !rule.kinds)?.executors ?? [];
    const { unavailable } = listWarnings(defaults, agents, planner);
    change([...rules, { kinds: [], executors: defaults.filter(id => !unavailable.includes(id)) }]);
    focus(() => root.current?.querySelector<HTMLInputElement>("[data-list-field=kinds]"));
  };
  return <div ref={root} className="pc-stack pc-stack--compact">
    {rules.length ? <ul className="pc-hub-repos">{rules.map((rule, index) => {
      const counts = listAvailability(rule.executors, agents, planner);
      return <li key={keys.current[index]} className="pc-hub-repo">
        <div className="pc-hub-chips">{rule.kinds?.length ? rule.kinds.map(kind => <Pill key={kind}>{kind}</Pill>) : <Pill>New list</Pill>}</div>
        <AgentChain ids={rule.executors} agents={agents} statuses />
        <p className="u3-muted">{agents.length ? `${counts.text} now.${counts.usable.length ? "" : onNoMatch === "queue" ? " These tasks wait in the queue if no fallback fits." : " Pacer reports a failure if no fallback fits."}` : "Availability unknown."}</p>
        <div><Button disabled={disabled} variant="quiet" aria-expanded={open === index} aria-label={`Edit list for ${kindLabel(rule)}`} onClick={() => setOpen(open === index ? null : index)}>{open === index ? "Close editor" : "Edit list"}</Button></div>
        {open === index && <div className="pc-stack pc-stack--compact">
          <ListField label={`List ${index + 1} task kinds`} marker="kinds" help="Separate task kinds with commas." value={rule.kinds} disabled={disabled}
            placeholder="For example, tests, docs" onText={text => patch(index, { ...rule, kinds: splitKinds(text) })} />
          <OrderWithPool label={`Agents for ${ruleTitle(rule)}`} title={`${kindLabel(rule)} tasks · in order`} disabled={disabled} empty="Add at least one agent to this list."
            items={rule.executors.map(id => ({ key: id, label: executorLabel(id) }))} onChange={executors => patch(index, { ...rule, executors })}
            pool={available.filter(id => !rule.executors.includes(id)).map(id => ({ key: id, label: executorLabel(id) }))} />
          <div><Button variant="quiet" disabled={disabled} aria-label={`Use the default list for ${ruleTitle(rule)}`} onClick={() => {
            keys.current.splice(index, 1); setOpen(null); change(rules.filter((_, i) => i !== index)); focus(() => root.current?.querySelector("[data-rule-add]"));
          }}>Use the default list</Button></div>
        </div>}
      </li>;
    })}</ul> : <p className="u3-muted">Every task kind uses the default list unless its repository has a list.</p>}
    <div><Button disabled={disabled} data-rule-add="" onClick={add}>Add a task-kind list</Button></div>
  </div>;
}

/** One repository's own list, replacing the default list for its tasks. */
function ProjectOrder({ source, executors, disabled, onChange }: { source: Extract<EligibilitySource, { kind: "project" }>; executors: string[]; disabled: boolean; onChange: (executors: string[]) => void }) {
  const root = useRef<HTMLDivElement>(null), focusAfter = useFocusAfterRender();
  const runner = (reference: string) => source.view.available.find(item => item.reference === reference);
  const useDefault = () => { focusAfter(() => buttons(root.current, "[data-executor-pool] button")[0] ?? root.current?.querySelector<HTMLElement>("[data-executor-pool]")); onChange([]); };
  return <div ref={root} className="pc-stack pc-stack--normal">
    <p>{source.view.executors ? "Pacer tries confirmed agents before unconfirmed fallbacks." : "Add agents to give this repository its own list."}</p>
    <OrderWithPool label={`Agents for ${source.repoLabel}`} disabled={disabled} onChange={onChange}
      empty={source.view.executors ? "Saving removes this override. Profile lists will apply." : "No list of its own yet."}
      items={executors.map(reference => ({ key: reference, id: runner(reference)?.id, label: runner(reference)?.label ?? executorLabel(reference),
        detail: !runner(reference) && <span className="u3-muted">Unavailable in the active profile</span> }))}
      pool={source.view.available.filter(item => !executors.includes(item.reference)).map(item => ({ key: item.reference, id: item.id, label: item.label }))} />
    {source.view.executors && executors.length > 0 && <div><Button disabled={disabled} onClick={useDefault}>Use profile lists instead</Button></div>}
  </div>;
}

function initialSetup(view: DispatcherConfigView, source: EligibilitySource): SetupDraft {
  const eligibility: EligibilityDraft = source.kind === "global"
    ? { kind: "global", saved: source.rules, draft: structuredClone(source.rules) }
    : { kind: "project", saved: source.view.executors ?? [], draft: [...(source.view.executors ?? [])], rev: source.view.rev };
  return { eligibility, savedLadder: view.config, ladder: structuredClone(view.config), strategy: view.strategy };
}

function invalidLists(eligibility: EligibilityDraft) {
  if (eligibility.kind !== "global" || !eligibilityChanges(eligibility)) return;
  if (eligibility.draft.some(rule => !rule.executors.length)) return "Each list needs at least one agent.";
  if (eligibility.draft.some(rule => rule.kinds && !rule.kinds.length)) return "Name the task kinds for each list.";
}

const capacityCopy = (capacity: string) => capacity === "comfortable" ? "needs spare capacity" : capacity === "usable" ? "needs some capacity" : "allows unknown capacity";

type RepositoryFix = { kind: "inherit" } | { kind: "extend"; agents: string[] } | { kind: "remove"; agent: string };
interface EditorProps {
  view: DispatcherConfigView;
  eligibility: EligibilitySource;
  onSaved: (notice: string) => void;
  onDirtyChange: (dirty: boolean) => void;
  onLadderDraft?: (draft: StrategyDraft | undefined) => void;
  notice?: string;
  repoLists?: number;
  between?: ComponentChildren;
  projects?: Policies;
  repos?: ScopeOption[];
  onEditRepo?: (key: string, fix?: RepositoryFix) => void;
  repoFix?: RepositoryFix;
}
const sections = [
  ["dispatcher-scope", "Repository list"], ["kind-lists", "Task-kind list"],
  ["executor-eligibility", "Default list"], ["decision-ladder", "How Pacer picks"],
] as const;

function StepTitle({ id, children, repository }: { id: string; children: ComponentChildren; repository?: boolean }) {
  return <div className="pc-hub-repo-title"><SectionHeading id={id}>{children}</SectionHeading>
    <Pill>{repository ? "Not part of any profile" : "In the profile"}</Pill></div>;
}

function Steps({ repoLists, hasRepos }: { repoLists?: number; hasRepos: boolean }) {
  const details = [repoLists === undefined ? "If configured" : `${repoLists} ${repoLists === 1 ? "repository" : "repositories"} with a list`,
    "Otherwise, if the kind has one", "Every other task", "Rank agents and check capacity"];
  return <section className="pc-stack pc-stack--compact"><SectionHeading>How a task finds its agent</SectionHeading>
    <ol className="pc-routing-steps">{sections.map(([id, title], index) => <li key={id}>
      {index || hasRepos ? <Button variant="quiet" onClick={() => {
        const target = document.getElementById(id); target?.focus(); target?.scrollIntoView({ block: "start" });
      }}>{index + 1} · {title}</Button> : <span>1 · Repository list</span>}
      <span className="u3-muted">{index === 0 && !hasRepos ? "This service has no repository lists" : details[index]}</span>
    </li>)}</ol></section>;
}

type PacingKey = "pacing.policy" | "pacing.planner_reserve";
type PacingEdits = Partial<Record<PacingKey, { base: string | number; value: string | number }>>;
function editDescription(saved: string[], draft: string[], changes: string[]) {
  if (changes.length) return `You changed ${changes.join(" and ")}.`;
  const added = draft.find(id => !saved.includes(id)), removed = saved.find(id => !draft.includes(id));
  if (added && !removed) return `You added ${executorLabel(added)} to the default list.`;
  if (removed && !added) return `You removed ${executorLabel(removed)} from the default list.`;
  const moved = draft.find((id, i) => saved[i] !== id && saved.filter(other => other !== id).join() === draft.filter(other => other !== id).join());
  if (moved) return `You moved ${executorLabel(moved)} to position ${draft.indexOf(moved) + 1} in the default list.`;
  return "You changed the default list.";
}

export function SetupEditor({ view, eligibility: source, onSaved, onDirtyChange, onLadderDraft, notice, repoLists, between, projects, repos = [], onEditRepo, repoFix }: EditorProps) {
  useDispatcherStyles();
  const { state, api } = useTaskContext(), ops = state.features.ops, agents = useHubAgents(), scoped = useScoped();
  const query = useContext(SettingsQueryContext), frame = useFrame();
  const global = source.kind === "global", profile = view.strategy || "default";
  const config = useResource<ConfigData>("config.get", {}, undefined, global && ops.has("config.get"));
  const incoming = initialSetup(view, source), latest = useRef(incoming); latest.current = incoming;
  const [setup, setSetup] = useState(() => {
    // A repository warning opens a draft against the freshly read revision. Save still checks that revision.
    if (repoFix && source.kind === "project" && incoming.eligibility.kind === "project") {
      const row = incoming.eligibility;
      const reference = (id: string) => source.view.available.find(agent => agent.id === id)?.reference;
      if (repoFix.kind === "inherit") row.draft = [];
      else if (repoFix.kind === "remove") row.draft = row.draft.filter(ref => ref !== (reference(repoFix.agent) ?? repoFix.agent));
      else for (const id of repoFix.agents) {
        const ref = reference(id);
        if (ref && !row.draft.includes(ref)) row.draft.push(ref);
      }
    }
    return incoming;
  });
  const [conflict, setConflict] = useState(false);
  const [edits, setEdits] = useState<PacingEdits>({}), [editingReserve, setEditingReserve] = useState(false);
  const [busy, setBusy] = useState(false), [copy, setCopy] = useState(false), [error, setError] = useState<unknown>();
  const [editingLadder, setEditingLadder] = useState(false), [savedCopy, setSavedCopy] = useState("");
  const [profilesRevision, reloadProfiles] = useState(0);
  const signature = JSON.stringify([incoming.eligibility.saved, source.kind === "project" ? source.view.rev : null, incoming.savedLadder, incoming.strategy]);
  useEffect(() => {
    setSetup(current => { const merged = reconcileSetup(current, latest.current); setConflict(merged.conflict); return merged.setup; });
  }, [signature]);
  const editEntries = Object.entries(edits) as [PacingKey, NonNullable<PacingEdits[PacingKey]>][];
  const pacingChanges = editEntries.filter(([key, edit]) => edit.value !== config.data?.keys[key]?.value);
  const pacingConflict = pacingChanges.some(([key, edit]) => edit.base !== config.data?.keys[key]?.value);
  const editPacing = (key: PacingKey, value: string | number) => {
    const base = config.data?.keys[key]?.value;
    if (typeof base !== "number" && typeof base !== "string") return;
    setEdits(current => {
      const next = { ...current };
      if (value === base) delete next[key]; else next[key] = { base: next[key]?.base ?? base, value };
      return next;
    });
  };
  const count = countSetupChanges(setup) + pacingChanges.length;
  const draftProfile = useRef(profile);
  if (!count) draftProfile.current = profile;
  const switched = count > 0 && draftProfile.current !== profile;
  const ladderDraft = strategyDraft(setup), ladderKey = JSON.stringify(ladderDraft);
  useEffect(() => { onLadderDraft?.(ladderDraft); }, [ladderKey]);
  useEffect(() => () => onLadderDraft?.(undefined), []);
  useEffect(() => { onDirtyChange(count > 0); }, [count > 0]);
  useEffect(() => { if (!count) { setSetup(discardSetup(latest.current)); setConflict(false); setEdits({}); } }, [count]);
  const discard = () => { setSetup(discardSetup(latest.current)); setConflict(false); setEdits({}); setError(undefined); setSavedCopy(""); };
  const invalid = invalidLists(setup.eligibility);
  const blocked = !state.connected ? reconnect : conflict || pacingConflict || switched ? "Another client changed these settings. Discard to load the saved values." : invalid;
  const disabled = busy || !state.connected;
  const setEligibility = (draft: Rule[] | string[]) => setSetup(current => ({ ...current, eligibility: { ...current.eligibility, draft } as EligibilityDraft }));
  // Without a matching rule, executorsFor falls back to all configured runners.
  const withDefault = (rules: Rule[]) => source.kind === "global" && !rules.some(rule => !rule.kinds)
    ? [...rules, { executors: source.available }] : rules;
  const rules = setup.eligibility.kind === "global" ? withDefault(setup.eligibility.draft) : [];
  const savedRules = source.kind === "global" ? withDefault(source.rules) : [];
  const defaults = rules.find(rule => !rule.kinds)?.executors ?? [];
  const savedDefault = savedRules.find(rule => !rule.kinds)?.executors ?? [];
  const planner = state.snapshot?.planner, plannerId = planner?.runner ?? state.snapshot?.executors?.find(row => row.rank === "planner")?.id ?? view.planner;
  const week = planner?.usageState?.windows.find(w => w.lengthS === 604800 || ["weekly", "week", "7d"].includes(w.name));
  const legacyWeek = !planner?.usageState && ["weekly", "week", "7d"].includes(planner?.window ?? "");
  const summary = rulesSummary({ list: savedDefault, agents, plannerRunner: plannerId });
  const changes = [!global && "the repository list", ruleChanges(savedRules.filter(r => r.kinds), rules.filter(r => r.kinds)) > 0 && "task-kind lists",
    ladderDraft && "the capacity steps", ...pacingChanges.map(([key]) => key === "pacing.policy" ? "the pacing policy" : "the planner reserve")].filter((v): v is string => !!v);
  if (changes.length && global && orderChanges(savedDefault, defaults)) changes.unshift("the default list");
  const validateBase = async () => {
    const saved = await api.call<DispatcherConfigView>("dispatch.config.get", {});
    if (saved.strategy !== draftProfile.current || (ladderDraft && JSON.stringify(saved.config) !== JSON.stringify(setup.savedLadder))) throw new Error("The active profile changed. Discard to load it.");
    if (setup.eligibility.kind === "global" && eligibilityChanges(setup.eligibility)) {
      const current = await api.call<{ rules: Rule[] }>("routing.get", {});
      if (JSON.stringify(current.rules) !== JSON.stringify(setup.eligibility.saved)) throw new Error("The agent lists changed in another client. Discard to load them.");
    }
    if (pacingChanges.length) {
      const current = await api.call<ConfigData>("config.get", {});
      if (pacingChanges.some(([key, edit]) => current.keys[key]?.value !== edit.base)) throw new Error("Pacing changed in another client. Discard to load it.");
    }
  };
  const save = async () => {
    if (busy || blocked || !count) return;
    if (ladderDraft) { setCopy(true); return; }
    setBusy(true); setError(undefined); setSavedCopy("");
    const done: string[] = [];
    try {
      if (global) await validateBase();
      done.push(...await saveSetup({ call: api.call.bind(api), setup, repo: source.kind === "project" ? { key: source.repo, label: source.repoLabel } : undefined, profile: { name: profile, reason: "" } }));
      for (const [key, edit] of pacingChanges) {
        await api.call("config.set", { key, value: edit.value });
        done.push(key === "pacing.policy" ? "the pacing policy" : "the planner reserve");
        setEdits(current => { const next = { ...current }; delete next[key]; return next; });
      }
      onSaved(`Saved ${done.join(" and ")}.`);
    } catch (failure) {
      setError(done.length ? new PartialSaveError(done, failure) : failure); onSaved("");
    } finally { config.reload(); setBusy(false); }
  };
  const saveCopy = async (name: string, reason: string) => {
    if (blocked) throw new Error(blocked);
    await validateBase();
    const set: Record<string, unknown> = Object.fromEntries(pacingChanges.map(([key, edit]) => [key, edit.value]));
    if (setup.eligibility.kind === "global" && eligibilityChanges(setup.eligibility)) set.routing = rules.map(rule => rule.kinds ? rule : { default: rule.executors });
    if (ladderDraft) set.dispatch = setup.ladder;
    const draft = { from: profile, ...(Object.keys(set).length && { set }), ...(reason && { description: reason }) };
    const result = await api.call<{ok: boolean; errors: string[]}>("strategy.preview", { draft });
    if (!result.ok) throw new Error(result.errors.join(" ") || "The profile could not be validated.");
    await api.call("strategy.save", { name, draft, reason: reason || "Saved from Who can run what" });
    discard(); setSavedCopy(`Saved ${name}. ${profile} is still active.`); reloadProfiles(value => value + 1);
  };
  const canCopy = global && ops.has("strategy.save") && ops.has("strategy.preview");
  const actions = useActions(), [refreshing, setRefreshing] = useState(false);
  const refresh = async () => {
    setRefreshing(true);
    try { await api.call("limits.refresh", {}); await actions?.refetch(); } catch (failure) { setError(failure); } finally { setRefreshing(false); }
  };
  const saveBar = <SaveBar inline alwaysVisible statusDot size="sm" count={count} scope={source.kind === "project" ? `${source.repoLabel} list` : undefined} busy={busy} onSave={() => void save()} onDiscard={discard}
    secondaryAction={canCopy && !ladderDraft && <Button size="sm" variant="ghost" disabled={!!blocked || disabled} onClick={() => setCopy(true)}>Save as new profile</Button>}
    blockedReason={blocked} notice={savedCopy || notice || undefined} saveLabel={ladderDraft ? "Save as new profile" : global ? `Save to ${profile}` : "Save repository list"}>
    {count > 0 && <p>{editDescription(savedDefault, defaults, changes)} Pacer uses the saved settings until you save.</p>}
    <ErrorMessage error={error} />
  </SaveBar>;
  const policy = edits["pacing.policy"]?.value ?? config.data?.keys["pacing.policy"]?.value;
  const reserve = edits["pacing.planner_reserve"]?.value ?? config.data?.keys["pacing.planner_reserve"]?.value;
  const sidebar = <div className="pc-routing-sidebar pc-stack pc-stack--section">
    {ops.has("strategy.list") && <DispatcherProfiles key={profilesRevision} dirty={!!count} disabled={disabled} repoLists={repoLists}
      onCopy={canCopy && !blocked ? () => setCopy(true) : undefined} onActivated={() => { discard(); onSaved("Profile switched."); config.reload(); }} />}
    {(ops.has("dispatch.explain") || ops.has("dispatch.preview")) && <DispatcherPreviewForm query={query} draft={ladderDraft} rules={savedRules} policies={projects?.data} />}
  </div>;
  useLayoutEffect(() => { if (global && frame?.details && !frame.inline && !frame.details.open) frame.details.toggle(); }, [global, !!frame?.details, frame?.inline]);
  if (source.kind === "project" && setup.eligibility.kind === "project") return <section className="pc-hub pc-stack pc-stack--normal">
    {!state.connected && !count && <p role="status">{reconnect}</p>}
    {between}<StepTitle id="repo-list-h" repository>{source.repoLabel} list</StepTitle>
    <ProjectOrder source={source} executors={setup.eligibility.draft} disabled={disabled} onChange={setEligibility} />{saveBar}
  </section>;
  if (source.kind !== "global") return null;
  const updateRule = (rule: Rule, ids: string[]) => setEligibility(rules.map(r => r === rule ? { ...r, executors: ids } : r));
  const groups = repositoryGroups(projects?.data ?? [], defaults, agents);
  const warnLists = [
    ...rules.map(rule => ({ name: rule.kinds ? kindLabel(rule) : "Default list", ids: rule.executors, rule, group: undefined })),
    ...groups.map(group => ({ name: group.repos.map(r => r.label).slice(0, 2).join(", ") + (group.repos.length > 2 ? ` and ${group.repos.length - 2} more` : ""), ids: group.ids, group, rule: undefined })),
  ];
  const readyDefaults = defaults.filter(id => id !== plannerId && agents.some(agent => agent.runner === id && !agent.failedTest && agent.readiness?.availability === "takes"));
  const warnings = warnLists.flatMap(({ name, ids, rule, group }) => {
    const { onlyPlanner, noneReady, unavailable } = listWarnings(ids, agents, plannerId);
    const fixRepository = (label: string, fix: RepositoryFix) => group && onEditRepo &&
      <RepoChooser repos={group.repos} disabled={!!count || disabled} onEdit={key => onEditRepo(key, fix)} label={label} />;
    const additions = readyDefaults.filter(id => !ids.includes(id));
    return [((group || rule?.kinds) && (onlyPlanner || noneReady)) && <Card key={name + "/none"} tone="warn"><strong>{name}</strong><p>{onlyPlanner ? "Only the planner is listed. Ordinary delegated work needs an executor." : "No listed agent is ready for ordinary work."}</p>
      {rule ? <div className="pc-hub-chips">{additions.length > 0 && <Button disabled={disabled} onClick={() => updateRule(rule, [...ids, ...additions])}>Add default-list agents</Button>}
        <Button disabled={disabled} onClick={() => setEligibility(rules.filter(r => r !== rule))}>Use the default list</Button></div> : <div className="pc-hub-chips">
        {additions.some(id => projects?.data?.find(p => p.repo.key === group?.repos[0]?.key)?.available.some(a => a.id === id)) && fixRepository("Add default-list agents", { kind: "extend", agents: additions })}
        {fixRepository("Use profile lists", { kind: "inherit" })}</div>}</Card>,
      ...unavailable.map(id => <Card key={name + "/" + id} tone="warn"><strong>{name}</strong>
        <p>{executorLabel(id)} is {agents.find(a => a.runner === id)?.readiness?.availability === "off" ? "switched off" : "failing its test task"} in position {ids.indexOf(id) + 1}.</p>
        <div className="pc-hub-chips">{rule && ids.length > 1 && <Button disabled={disabled} onClick={() => updateRule(rule, ids.filter(v => v !== id))}>Remove {executorLabel(id)}</Button>}
          {group && fixRepository(ids.length > 1 ? "Remove " + executorLabel(id) : "Use profile lists", ids.length > 1 ? {kind:"remove", agent:id} : {kind:"inherit"})}<ButtonLink href={scoped(hrefFor(routes.agents(id)))}>Open agent</ButtonLink></div></Card>)].filter(Boolean);
  });
  return <div className="pc-hub pc-stack pc-stack--section">
    <Card tone="sunken" className="pc-stack pc-stack--normal" aria-labelledby="active-profile-h">
      <div className="pc-hub-chips"><SectionHeading id="active-profile-h">Active profile</SectionHeading><code>{profile}</code>{count > 0 && <Pill tone="warn">Edited, not saved</Pill>}</div>
      <p>A profile holds steps 2 to 4 below and the planner’s reserve. Repository lists are independent. Pacer only changes profile when you switch it.</p>
      {saveBar}
      <section className="pc-stack pc-stack--compact" aria-labelledby="rules-now-h"><SectionHeading id="rules-now-h">Right now</SectionHeading>
        {agents.length ? <><p>{summary.headline}</p><div className="pc-hub-chips"><Pill tone="good">{summary.usable.length} can take work</Pill><Pill tone={summary.held ? "warn" : "neutral"}>{summary.held} held back</Pill></div></> : <p>Waiting for agent availability.</p>}
        <div className="pc-weekly"><span>{executorLabel(plannerId)} · weekly usage</span><UsageMeter size="row" label="Planner weekly usage" used={week?.usedPct ?? (legacyWeek ? planner?.usedPct ?? null : null)}
          pace={week?.pace ?? (legacyWeek ? planner?.pacePct ?? null : null)} tone={paceStatus(week?.verdict ?? planner?.verdict ?? "unknown").tone}
          stale={week ? week.stale : legacyWeek && planner?.stale} staleAt={planner?.usageState?.observedAt ?? undefined} /></div>
        {summary.skipped.length > 0 && ops.has("limits.refresh") && <div><Button variant="quiet" busy={refreshing} onClick={() => void refresh()}>Refresh readings</Button></div>}
      </section>
    </Card>
    {!state.connected && <p role="status">{reconnect}</p>}
    {warnings.length > 0 && <section className="pc-stack pc-stack--compact"><SectionHeading>Needs you</SectionHeading>{warnings}</section>}
    <Steps repoLists={repoLists} hasRepos={!!projects} />
    {projects && onEditRepo && <RepositoryLists policies={projects.data} error={projects.error} repos={repos} defaults={defaults} planner={plannerId} disabled={!!count || disabled} reason={count ? "Save or discard your changes to switch lists." : undefined} onEdit={onEditRepo} />}
    {between}
    <section id="kind-lists" tabIndex={-1} className="pc-stack pc-stack--normal"><StepTitle id="kind-lists-h">2 · Task-kind lists</StepTitle>
      <KindRules rules={rules} planner={plannerId} onNoMatch={setup.ladder.onNoMatch} available={source.available} disabled={disabled} onChange={setEligibility} /></section>
    <section id="executor-eligibility" tabIndex={-1} className="pc-stack pc-stack--normal"><StepTitle id="default-list-h">3 · Default list · every other task</StepTitle>
      <DefaultList rules={rules} saved={savedDefault} available={source.available} disabled={disabled} onChange={setEligibility} />
      {savedDefault.filter(id => !defaults.includes(id)).map(id => <span key={id}>{executorLabel(id)} <Pill>Removed · not saved</Pill></span>)}</section>
    <section id="decision-ladder" tabIndex={-1} className="pc-stack pc-stack--normal"><StepTitle id="decision-ladder-h">4 · How Pacer picks</StepTitle>
      {typeof policy === "string" && <><SectionHeading as="h3">Pacing policy</SectionHeading>
        <RadioChoices label="Pacing policy" name="dispatcher-pacing" value={policy} disabled={disabled || !ops.has("config.set")} layout="options" onChange={value => editPacing("pacing.policy", value)}
          options={Object.entries(POLICY_LABELS).map(([value, label]) => ({ value, label: <><strong>{label}</strong><span className="pc-policy-detail">{POLICY_COPY[value]}</span></> }))} />
        <p className="u3-muted">Repository lists keep their configured order. Unconfirmed agents follow confirmed agents.</p></>}
      {typeof reserve === "number" && <div className="pc-stack pc-stack--compact"><SectionHeading as="h3">Planner reserve</SectionHeading>
        <p>{executorLabel(plannerId)} keeps {reserve}% of its window for the end. Pacer reduces its pace target by this share.</p>
        {ops.has("config.set") && <div className="pc-hub-chips"><Button aria-expanded={editingReserve} onClick={() => setEditingReserve(!editingReserve)}>Change reserve</Button>
          {editingReserve && <><Button aria-label="Decrease planner reserve" disabled={disabled || reserve <= 0} onClick={() => editPacing("pacing.planner_reserve", Math.max(0, reserve - 5))}>−5%</Button>
            <Button aria-label="Increase planner reserve" disabled={disabled || reserve >= 99} onClick={() => editPacing("pacing.planner_reserve", Math.min(99, reserve + 5))}>+5%</Button></>}</div>}</div>}
      {config.error && <DispatcherReadError error={config.error} reload={config.reload} subject="pacing settings" />}
      <SectionHeading as="h3">Capacity steps</SectionHeading>
      {view.config.engine !== "ladder" && <p>This profile uses a plugin choice method. If the plugin cannot decide, Pacer {view.config.engineFallback === "ladder" ? "uses the fallback steps below" : "queues the work"}.</p>}
      {(view.config.engine === "ladder" || view.config.engineFallback === "ladder") && <>
        <ol className="pc-choice-ladder pc-hub-ladder">{setup.ladder.steps.map((step, i) => <li key={step.id}><span className="pc-ladder-number">{i + 1}</span>
          <span className="pc-hub-ladder__text"><strong>{stepName(step.id)}</strong><span className="u3-muted">{step.match.kind ? `${step.match.kind} tasks` : "Any task kind"} · {capacityCopy(step.capacity)}</span></span></li>)}
          <li><span className="pc-ladder-number">·</span><span><strong>Nobody fits</strong><span className="pc-policy-detail">{setup.ladder.onNoMatch === "fail" ? "Pacer reports that nobody can take the task" : "The task waits in the queue until someone can take it"}</span></span></li></ol>
        <div><Button aria-expanded={editingLadder} onClick={() => setEditingLadder(!editingLadder)}>Edit choice method</Button></div>
        {editingLadder && <><p className="u3-muted">Save changes to the capacity steps as a new profile, then switch to use it.</p>
          <DispatcherLadderFields config={setup.ladder} disabled={disabled} onChange={ladder => setSetup(current => ({ ...current, ladder }))} /></>}
      </>}
    </section>
    {copy && <SaveProfileDialog close={() => setCopy(false)} save={saveCopy} />}
    {frame && !frame.inline ? <FrameSlot name="right">{sidebar}</FrameSlot> : sidebar}
  </div>;
}

function ScopedEditor({ view, scope, repoLabel, onSaved, onDirtyChange, onLadderDraft, notice, repoLists, between, projects, repos, onEditRepo, repoFix }: Pick<EditorProps, "projects" | "repos" | "onEditRepo" | "repoFix"> & { view: DispatcherConfigView; scope: string; repoLabel: string; onSaved: (notice: string) => void; onDirtyChange: (dirty: boolean) => void; onLadderDraft?: (draft: StrategyDraft | undefined) => void; notice: string; repoLists?: number; between?: ComponentChildren }) {
  const query = useResource<{ rules: Rule[]; available: string[] } | ProjectStrategyView>(scope ? "project.strategy.get" : "routing.get", scope ? { repo: scope } : {});
  const data = query.data;
  if (!data) return <section id="executor-eligibility" aria-label="Who can run what">
    <p role={query.error ? "alert" : "status"}>{query.error ? "Agent lists could not be loaded." : "Loading agent lists…"}</p>
    <ErrorMessage error={query.error} />{query.error && <div><Button onClick={query.reload}>Try again</Button></div>}
  </section>;
  const source: EligibilitySource = scope && "repo" in data ? { kind: "project", repo: scope, repoLabel, view: data } : { kind: "global", rules: (data as { rules: Rule[] }).rules, available: (data as { available: string[] }).available };
  return <>
    <DispatcherReadError error={query.error} reload={query.reload} subject="agent lists" />
    <SetupEditor view={view} eligibility={source} onDirtyChange={onDirtyChange} onLadderDraft={onLadderDraft} notice={notice} repoLists={repoLists} between={between} projects={projects} repos={repos} onEditRepo={onEditRepo} repoFix={repoFix}
      onSaved={message => { onSaved(message); query.reload(); }} />
  </>;
}

type ScopeOption = { value: string; label: string; ownList?: boolean };
type Policies = ReturnType<typeof useResource<ProjectStrategyView[]>>;
/** Repositories with a saved list stay editable even when their checkout is absent. */
function ProjectScopeOptions({ children }: { children: (options: ScopeOption[], policies: Policies | undefined, listError: ComponentChildren) => ComponentChildren }) {
  const { state } = useTaskContext();
  const policies = useResource<ProjectStrategyView[]>("project.strategy.list", {});
  const options = new Map((state.snapshot?.repos ?? []).map(repo => [repo.key, repo.label]));
  for (const policy of policies.data ?? []) if (!options.has(policy.repo.key)) options.set(policy.repo.key, `${policy.repo.label} (no checkout)`);
  const listError = <DispatcherReadError error={policies.error} reload={policies.reload} subject="repository lists" />;
  return <>{children([...options].map(([value, label]) => ({ value, label, ownList: policies.data?.some(policy => policy.repo.key === value && !!policy.executors) })), policies, listError)}</>;
}

/** Who can run what: the lists, the repositories with their own list and the choice method; Try a task follows it. */
export function DispatcherGuidedSetup({ view, onSaved, onLadderDraft }: { view: DispatcherConfigView; onSaved: () => void; onLadderDraft?: (draft: StrategyDraft | undefined) => void }) {
  const { state } = useTaskContext();
  const ops = state.features.ops;
  const projectOps = ["get", "list", "set", "remove"].every(op => ops.has(`project.strategy.${op}`));
  if (!ops.has("routing.get") || !ops.has("routing.set")) return <Section id="dispatcher-scope" title="Who can run what"><p>Update the service to edit agent lists here.</p></Section>;
  return projectOps ? <ProjectScopeOptions>{(repos, policies, listError) => <GuidedSetup view={view} onSaved={onSaved} onLadderDraft={onLadderDraft} repos={repos} policies={policies} listError={listError} />}</ProjectScopeOptions>
    : <GuidedSetup view={view} onSaved={onSaved} onLadderDraft={onLadderDraft} repos={[]} />;
}

function RepoChooser({ repos, disabled, onEdit, label = "Edit list" }: { repos: ProjectStrategyView["repo"][]; disabled: boolean; onEdit: (key: string) => void; label?: string }) {
  const [choosing, setChoosing] = useState(false);
  return <div className="pc-hub-chips"><Button disabled={disabled} aria-expanded={repos.length > 1 ? choosing : undefined}
    onClick={() => repos.length === 1 ? onEdit(repos[0]!.key) : setChoosing(!choosing)}>{label}</Button>
    {choosing && <ChoicePicker aria-label="Choose a repository to edit" value="" disabled={disabled} searchable={repos.length > 8}
      options={[{ value: "", label: "Choose a repository" }, ...repos.map(repo => ({ value: repo.key, label: repo.label }))]} onValueChange={key => { if (key) onEdit(key); }} />}</div>;
}

export function RepositoryLists({ policies, error, repos, defaults = [], planner, disabled, reason, onEdit }: {
  policies?: ProjectStrategyView[]; error?: unknown; repos: ScopeOption[]; defaults?: string[]; planner?: string | null; disabled: boolean; reason?: string; onEdit: (repo: string) => void;
}) {
  const agents = useHubAgents(), groups = repositoryGroups(policies ?? [], defaults, agents);
  const [expanded, setExpanded] = useState<string[]>([]);
  const without = repos.filter(repo => !repo.ownList).map(repo => ({ key: repo.value, label: repo.label }));
  return <section id="dispatcher-scope" tabIndex={-1} className="pc-stack pc-stack--normal"><StepTitle id="repo-lists-h" repository>1 · Repository lists</StepTitle>
    {!policies ? <p role="status">{error ? "Repository lists could not be loaded." : "Loading repository lists…"}</p> : groups.length ?
      <ul className="pc-hub-repos">{groups.map(group => {
        const key = group.repos[0]!.key, all = expanded.includes(key), counts = listAvailability(group.ids, agents, planner);
        return <li key={key} className="pc-hub-repo"><AgentChain ids={group.ids} agents={agents} />
          <div className="pc-hub-chips"><Pill>{group.repos.length} {group.repos.length === 1 ? "repository" : "repositories"}</Pill>
            <Pill tone={counts.tone}>{agents.length ? counts.text : "Availability unknown"}</Pill></div>
          <p className="u3-muted">Compared with the default list · {group.caption}</p>
          <div className="pc-hub-chips">{(all ? group.repos : group.repos.slice(0, 6)).map(repo => <code key={repo.key}>{repo.label}</code>)}
            {group.repos.length > 6 && <Button variant="quiet" aria-expanded={all} onClick={() => setExpanded(all ? expanded.filter(k => k !== key) : [...expanded, key])}>{all ? "Show fewer" : `and ${group.repos.length - 6} more`}</Button>}</div>
          <RepoChooser repos={group.repos} disabled={disabled} onEdit={onEdit} /></li>;
      })}</ul> : <p>No repository has its own list. Profile lists apply.</p>}
    {policies && without.length > 0 && <RepoChooser repos={without} onEdit={onEdit} disabled={disabled} label="Give a repository its own list" />}
    {reason && <p className="u3-muted">{reason}</p>}
  </section>;
}

function GuidedSetup({ view, onSaved, onLadderDraft, repos, policies, listError }: { view: DispatcherConfigView; onSaved: () => void; onLadderDraft?: (draft: StrategyDraft | undefined) => void; repos: ScopeOption[]; policies?: Policies; listError?: ComponentChildren }) {
  const [scope, setScope] = useState(""), [dirty, setDirty] = useState(false), [notice, setNotice] = useState("");
  const [repoFix, setRepoFix] = useState<RepositoryFix>();
  const pick = (value: string, fix?: RepositoryFix) => {
    if (dirty || value === scope) return;
    setRepoFix(fix); setScope(value); setNotice("");
  };
  const reason = dirty ? "Save or discard your changes to switch lists." : undefined;
  // Unknown until project.strategy.list answers: Right now keeps its qualifier meanwhile.
  const repoLists = policies?.data ? policies.data.filter(policy => policy.executors?.length).length : undefined;
  const label = repos.find(option => option.value === scope)?.label ?? scope;
  const between = scope ? <section className="pc-stack pc-stack--compact" id="dispatcher-scope" aria-label="Choose a repository">
    <div className="pc-hub-scope">
      <span className="dispatcher-repo-picker"><ChoicePicker aria-label="Repository" className="pc-choice-picker--mono" value={scope} searchable={repos.length > 8} disabled={dirty} options={repos} onValueChange={pick} /></span>
      {repos.find(repo => repo.value === scope)?.ownList && <Pill tone="info">Has its own list</Pill>}
      <Button size="sm" variant="secondary" disabled={dirty} aria-describedby={reason ? "dispatcher-scope-reason" : undefined} onClick={() => pick("")}>Back to routing settings</Button>
    </div>
    {reason && <p id="dispatcher-scope-reason" className="u3-muted">{reason}</p>}
    {listError}
  </section> : listError;
  return <ScopedEditor key={scope} view={view} scope={scope} notice={notice} repoLabel={label} repoLists={repoLists} between={between} projects={policies} repos={repos} onEditRepo={pick} repoFix={repoFix}
    onDirtyChange={setDirty} onLadderDraft={onLadderDraft} onSaved={message => { setNotice(message); policies?.reload(); onSaved(); }} />;
}
