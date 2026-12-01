import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import type { AttentionItem } from "../../../../src/attention/types";
import type { TaskDetail } from "../../../../src/core/task-detail";
import type { AgentSession } from "../../../../src/session/agents";
import type { TerminalRecord } from "../../../../src/terminal/workspace";
import { agentInfo, markAgent } from "../../../../src/view-model/agents";
import { holdsTask } from "../../../../src/view-model/run-gate";
import type { ClientTask as ApiTask } from "../../../../src/view-model/snapshot";
import { taskTree, workTasks, type TreeTokens, type WorkRow } from "../../../../src/view-model/task-tree";
import { ago } from "../../../../src/view-model/time";
import { agentSessionLabel, executorLabel } from "../../../../src/view-model/words";
import { ActionMenu } from "../../ds/ActionMenu";
import { AgentMark } from "../../ds/AgentMark";
import { Button, IconButton } from "../../ds/Button";
import { Checkbox, TextInput } from "../../ds/Controls";
import { Dialog } from "../../ds/Dialog";
import { Icon } from "../../ds/icons";
import { EmptyState, FilterChip, SegmentedControl } from "../../ds/Patterns";
import { useDialogs } from "../../ds/useDialogs";
import { AppLink } from "../../navigation";
import { routes, type RouteQuery } from "../../router";
import { NARROW_MEDIA, useMedia } from "../../shell/narrow";
import { useWorkspaceKey, useWorkspaceState } from "../../workspace/state";
import { ErrorMessage, useTaskContext } from "../task-shared";
import { tokenValue, type TraceTree } from "../trace/model";
import type { ComponentType } from "preact";
import {
  FILTER_CHIPS,
  canDismissChain,
  filterChipCounts,
  foldRetryChains,
  resolveDismissEligibility,
  organizeWorkspaceTasks,
  selectedDismissableIds,
  sessionIconStrip,
  workspaceCardPrimaryAction,
  workspaceListKeepsTask,
  type FoldedWorkspaceTask,
  type OrganizeTask,
  type WorkspaceFilter,
  type WorkspaceGroupBy,
} from "./organize";
import {
  PendingDismissController,
  dismissUndoCopy,
} from "./pending-dismiss";
import { Tooltip } from "../../ds/Tooltip";

type DismissRecords = {
  tasks: OrganizeTask[];
  attention?: AttentionItem[];
  nodes: Map<string, import("../../../../src/view-model/task-tree").TaskNodeView>;
  membersById: Map<string, readonly OrganizeTask[]>;
  work?: WorkRow[];
};

/** Fresh records for commit-time checks — set by the mounted list, falls back to API. */
const dismissRecords = {
  current: null as null | (() => Promise<DismissRecords>),
};

const pendingDismiss = new PendingDismissController({
  now: () => Date.now(),
  setTimeout: (fn, ms) => setTimeout(fn, ms),
  clearTimeout: (id) => clearTimeout(id),
  dismiss: (ids, expect_rev) => dismissApi.current(ids, expect_rev),
  resolve: async (ids) => {
    const records = await (dismissRecords.current?.() ?? Promise.resolve({
      tasks: [] as OrganizeTask[],
      nodes: new Map(),
      membersById: new Map<string, readonly OrganizeTask[]>(),
    }));
    return resolveDismissEligibility(ids, records);
  },
  revsFor: (ids) => Object.fromEntries(ids.map(id => [id, dismissRevCache.current[id]])),
});

const dismissApi = { current: async (_ids: string[], _expect_rev?: number) => {} };
const dismissRevCache = { current: {} as Record<string, number | undefined> };

/** Test helper: clear module-scoped undo state between DOM cases. */
export function resetWorkspaceDismissForTests() {
  pendingDismiss.undo();
  pendingDismiss.clearError();
  dismissRecords.current = null;
  dismissRevCache.current = {};
}

function usePendingDismiss(
  reload: () => void,
  loadRecords: () => Promise<DismissRecords>,
) {
  const { api } = useTaskContext();
  const [, bump] = useState(0);
  useEffect(() => pendingDismiss.subscribe(() => bump(n => n + 1)), []);
  useEffect(() => {
    dismissRecords.current = async () => {
      const records = await loadRecords();
      dismissRevCache.current = Object.fromEntries(records.tasks.map(task => [task.id, task.rev]));
      return records;
    };
    return () => {
      // Keep the last loader so an unmounted list can still flush with fresh store/API reads.
    };
  }, [loadRecords]);
  useEffect(() => {
    dismissApi.current = async (ids, expect_rev) => {
      await api.call("task.dismiss", { ids, ...(expect_rev ? { expect_rev } : {}) });
      reload();
    };
  }, [api, reload]);
  useEffect(() => {
    const onHide = () => { void pendingDismiss.flush(); };
    window.addEventListener("pagehide", onHide);
    return () => window.removeEventListener("pagehide", onHide);
  }, []);
  return pendingDismiss;
}

export function WorkspaceList({
  id, query, tasks, work, attention, details, agents, shells, selected, expanded, activePanel, historyError, loading,
  membersFor, shellFor, onSelect, onToggle, onSession, onShell, onAgent, onAttempt, onReloadHistory, onClearSelection, onRestoreSelection,
}: {
  id?: string;
  query: RouteQuery;
  tasks: ApiTask[];
  work: WorkRow[];
  attention?: AttentionItem[];
  details: Map<string, TaskDetail>;
  agents: AgentSession[];
  shells: TerminalRecord[];
  selected?: string;
  expanded: Record<string, boolean>;
  activePanel: string;
  historyError?: unknown;
  loading?: boolean;
  membersFor: (task: ApiTask) => ApiTask[];
  shellFor: (task: ApiTask, s: TerminalRecord) => boolean;
  onSelect: (task: ApiTask) => void;
  onToggle: (taskId: string) => void;
  onSession: (task: ApiTask) => void;
  onShell: (task: ApiTask, s: TerminalRecord) => void;
  onAgent: (agent: AgentSession) => void;
  onAttempt: (task: ApiTask, n: number, label: string) => void;
  onReloadHistory: () => void;
  onClearSelection?: () => void;
  onRestoreSelection?: (taskId: string) => void;
}) {
  const key = useWorkspaceKey(id);
  const now = Date.now() / 1000;
  const [groupBy, setGroupBy] = useWorkspaceState<WorkspaceGroupBy>(key, "groupBy", "status");
  const [listFilter, setListFilter] = useWorkspaceState<WorkspaceFilter>(key, "listFilter", "all");
  const [collapsed, setCollapsed] = useWorkspaceState<Record<string, boolean>>(key, "collapsed", {});
  const [search, setSearch] = useWorkspaceState(key, "search", "");
  const [selecting, setSelecting] = useWorkspaceState(key, "selecting", false);
  const [checked, setChecked] = useWorkspaceState<Record<string, boolean>>(key, "checked", {});
  const [triesOpen, setTriesOpen] = useWorkspaceState<Record<string, boolean>>(key, "triesOpen", {});
  const [actionError, setActionError] = useState<unknown>();
  const [retryTask, setRetryTask] = useState<{ task: TaskDetail; tree?: TraceTree } | null>(null);
  const [FailureView, setFailureView] = useState<ComponentType<{ task: TaskDetail; query: RouteQuery; reload: () => void; tree?: TraceTree; retryOnly?: boolean }> | null>(null);
  const undoButton = useRef<HTMLButtonElement>(null);
  const selectButton = useRef<HTMLButtonElement>(null);
  const liveRegion = useRef<HTMLParagraphElement>(null);
  const undoBarFocused = useRef(false);
  const clearedSelection = useRef<string>();
  // Start unset so a selected card in collapsed Done opens on first mount.
  const prevSelected = useRef<string | undefined>(undefined);
  const dialogs = useDialogs();
  const { api, state } = useTaskContext();

  const nodes = useMemo(
    () => taskTree({ tasks, attention }, { now, extra: workTasks(work) }),
    [tasks, attention, work, now],
  );
  const nodeMap = useMemo(() => new Map(nodes.map(node => [node.id, node])), [nodes]);

  const loadDismissRecords = useMemo(() => async (): Promise<DismissRecords> => {
    let freshTasks = (state.snapshot?.tasks ?? tasks) as OrganizeTask[];
    let freshAttention = state.snapshot?.attention ?? attention;
    // Never swallow task.list failures — commit must restore cards and show the error.
    const listed = await api.call<{ tasks: ApiTask[] }>("task.list", { all: true, limit: 100, ...(query.repo ? { repo: query.repo } : {}) });
    if (listed?.tasks?.length) {
      const byId = new Map(freshTasks.map(task => [task.id, task]));
      for (const task of listed.tasks) byId.set(task.id, task);
      freshTasks = [...byId.values()];
    }
    const freshNodes = taskTree(
      { tasks: freshTasks as ApiTask[], attention: freshAttention },
      { now: Date.now() / 1000, extra: workTasks(work) },
    );
    const nodesById = new Map(freshNodes.map(node => [node.id, node]));
    const membersById = new Map(freshTasks.map(task => [task.id, membersFor(task as ApiTask)]));
    dismissRevCache.current = Object.fromEntries(freshTasks.map(task => [task.id, task.rev]));
    return { tasks: freshTasks, attention: freshAttention, nodes: nodesById, membersById, work };
  }, [api, state.snapshot, tasks, attention, work, membersFor, query.repo]);

  const dismiss = usePendingDismiss(onReloadHistory, loadDismissRecords);

  const hidden = new Set(dismiss.hiddenIds());
  const listTasks = tasks.filter(task => {
    if (hidden.has(task.id)) return false;
    return workspaceListKeepsTask(task);
  });
  const folded = foldRetryChains(listTasks, nodes, now);
  const counts = filterChipCounts(folded);
  const organized = organizeWorkspaceTasks(folded, {
    groupBy,
    filter: listFilter,
    query: search,
    collapsed,
  });
  const dismissCtx = {
    nodes: nodeMap,
    membersById: new Map(folded.map(card => [card.id, membersFor(tasks.find(task => task.id === card.id) ?? card.task as ApiTask)])),
    holdsTask: (taskId: string) => holdsTask(attention, taskId),
  };
  const checkedIds = Object.keys(checked).filter(taskId => checked[taskId] && folded.some(f => f.id === taskId));
  const selectedDismiss = selectedDismissableIds(checkedIds, folded.map(card => ({
    ...card,
    chainTasks: card.chainIds
      .map(chainId => tasks.find(task => task.id === chainId) ?? (chainId === card.id ? card.task : undefined))
      .filter(Boolean) as OrganizeTask[],
  })), dismissCtx);
  const undoCount = dismiss.cardCount();
  const showBulk = selecting && checkedIds.length > 0;
  const showUndo = dismiss.canUndo() && undoCount > 0 && !showBulk;
  const searching = search.trim().length > 0;
  const reallyEmpty = !loading && !tasks.length && !folded.length;
  const noMatches = !loading && !reallyEmpty && organized.empty;
  const liveMessage = showBulk
    ? `${selectedDismiss.ids.length} dismissable of ${checkedIds.length} selected${selectedDismiss.reason ? `. ${selectedDismiss.reason}` : ""}`
    : showUndo
      ? dismissUndoCopy(undoCount)
      : noMatches
        ? "No task matches. Clear the search or pick another filter."
        : reallyEmpty
          ? "No tasks yet"
          : "";

  const queueDismiss = (cards: FoldedWorkspaceTask[]) => {
    const chains = cards
      .map(card => {
        const chainTasks = card.chainIds
          .map(chainId => tasks.find(task => task.id === chainId) ?? (chainId === card.id ? card.task as ApiTask : undefined))
          .filter(Boolean) as OrganizeTask[];
        const check = canDismissChain(chainTasks.length ? chainTasks : [card.task], {
          ...dismissCtx,
          membersById: new Map(card.chainIds.map(chainId => {
            const task = tasks.find(row => row.id === chainId) ?? (chainId === card.id ? card.task as ApiTask : undefined);
            return [chainId, task ? membersFor(task as ApiTask) : []];
          })),
        });
        return check.ok ? [card.id, ...card.chainIds.filter(id => id !== card.id)] : null;
      })
      .filter(Boolean) as string[][];
    if (!chains.length) return;
    const dismissedIds = new Set(chains.flat());
    // Undo selects the task again, unless another one was picked in the meantime.
    clearedSelection.current = selected && dismissedIds.has(selected) ? selected : undefined;
    if (clearedSelection.current) onClearSelection?.();
    // Record before queue so a sync re-render cannot miss focus-in-bar for expiry.
    undoBarFocused.current = true;
    dismiss.queue(chains);
    setChecked({});
    setSelecting(false);
    setActionError(undefined);
    requestAnimationFrame(() => (undoButton.current ?? selectButton.current)?.focus());
  };

  useEffect(() => {
    if (selected && selected !== prevSelected.current) {
      const card = folded.find(row => row.id === selected || row.chainIds.includes(selected));
      if (card) {
        const sectionKey = groupBy === "project" ? `project:${card.repo ?? "No project"}` : card.section;
        setCollapsed(prev => ({ ...prev, [sectionKey]: false }));
        if (!expanded[card.id] && selected !== card.id) onToggle(card.id);
      }
    }
    prevSelected.current = selected;
  }, [selected, folded, groupBy, expanded, onToggle, setCollapsed]);

  useLayoutEffect(() => {
    if (liveRegion.current) liveRegion.current.textContent = liveMessage;
  }, [liveMessage]);

  useEffect(() => {
    if (!showUndo) return;
    const onFocusIn = (event: FocusEvent) => {
      const target = event.target as HTMLElement | null;
      if (target === undoButton.current || target?.closest?.(".pc-workspace-list__bar")) {
        undoBarFocused.current = true;
      }
    };
    document.addEventListener("focusin", onFocusIn);
    return () => document.removeEventListener("focusin", onFocusIn);
  }, [showUndo]);

  // When the undo window ends, recover focus only if it was actually lost with the bar.
  useLayoutEffect(() => {
    if (showUndo) return;
    if (!undoBarFocused.current) return;
    undoBarFocused.current = false;
    const active = document.activeElement;
    if (active === document.body || active == null) {
      selectButton.current?.focus({ preventScroll: true });
    }
  }, [showUndo]);

  return <div className="pc-workspace-list">
    <div className="pc-workspace-list__toolbar">
      <div className="pc-workspace-list__head">
        <b>Workspace</b>
        <Button ref={selectButton} variant="quiet" size="sm" className="pc-workspace-list__select" onClick={() => {
          setSelecting(!selecting);
          setChecked({});
        }}>{selecting ? "Cancel" : "Select"}</Button>
        <AppLink to={routes.tasks(query)}>All tasks</AppLink>
      </div>
      <TextInput type="search" aria-label="Search tasks" placeholder="Search title, project, #number" value={search} onInput={e => setSearch(e.currentTarget.value)} />
      <div className="pc-workspace-list__group">
        <span className="pc-workspace-list__group-label">Group by</span>
        <SegmentedControl label="Group by" value={groupBy} options={[{ value: "status", label: "Status" }, { value: "project", label: "Project" }]} onChange={value => setGroupBy(value as WorkspaceGroupBy)} />
      </div>
      <div className="pc-workspace-list__filters" role="group" aria-label="Task filters">
        {FILTER_CHIPS.map(chip => (
          <FilterChip key={chip.key} selected={listFilter === chip.key} onClick={() => setListFilter(chip.key)}>
            {chip.label} <span className="pc-workspace-list__chip-count">{counts[chip.key]}</span>
          </FilterChip>
        ))}
      </div>
    </div>
    <p ref={liveRegion} className="sr-only" role="status" aria-live="polite" />
    <ErrorMessage error={dismiss.error()} />
    <ErrorMessage error={historyError ?? actionError} />
    <div data-scroll-id="pc-workspace-list" className="pc-workspace-list__body">
      {organized.sections.map(section => (
        <section key={section.key} className="pc-workspace-section" aria-label={section.name}>
          <div className="pc-workspace-section__head">
            {searching ? (
              <h2 className="pc-workspace-section__heading">
                <span>{section.name}</span>
                <span className="pc-workspace-section__count">{section.count}</span>
              </h2>
            ) : (
              <Button
                variant="quiet"
                className="pc-workspace-section__toggle"
                aria-expanded={section.open}
                onClick={() => setCollapsed(prev => ({ ...prev, [section.key]: section.open }))}
              >
                <span className={section.open ? undefined : "pc-workspace-section__chev--closed"} aria-hidden="true"><Icon name="chevron-down" /></span>
                <span>{section.name}</span>
                <span className="pc-workspace-section__count">{section.count}</span>
              </Button>
            )}
            {section.dismissAll && (() => {
              const sectionCards = (organizeWorkspaceTasks(folded, { groupBy, filter: listFilter, query: search, collapsed: { ...collapsed, [section.key]: false }, selectedIds: selected ? [selected] : [] })
                .sections.find(s => s.key === section.key)?.cards ?? [])
                .filter(card => canDismissChain(
                  card.chainIds
                    .map(chainId => tasks.find(row => row.id === chainId) ?? (chainId === card.id ? card.task : undefined))
                    .filter(Boolean) as OrganizeTask[],
                  dismissCtx,
                ).ok);
              return sectionCards.length > 0 ? (
                <Button variant="quiet" size="sm" className="pc-workspace-section__clear" aria-label={`Dismiss all in ${section.name}`} onClick={() => queueDismiss(sectionCards)}>Dismiss all</Button>
              ) : null;
            })()}
          </div>
          {section.open && section.cards.map(card => {
            const task = tasks.find(t => t.id === card.id) ?? card.task as ApiTask;
            const chainTasks = card.chainIds.map(chainId => tasks.find(t => t.id === chainId)).filter(Boolean) as ApiTask[];
            const cardMembers = [
              ...membersFor(task),
              ...chainTasks.flatMap(chainTask => membersFor(chainTask).filter(member => member.id !== task.id)),
            ];
            const uniqueMembers = [...new Map(cardMembers.map(member => [member.id, member])).values()];
            const cardAgents = agents.filter(s => card.chainIds.includes(s.task_id) || uniqueMembers.some(m => m.id === s.task_id));
            const cardShells = shells.filter(s => chainTasks.some(chainTask => shellFor(chainTask, s)) || shellFor(task, s));
            const chainSelected = !!selected && (card.chainIds.includes(selected) || uniqueMembers.some(m => m.id === selected));
            // Sessions expand on the card head only so older try ids stay collapsible.
            const chainExpanded = !!expanded[task.id];
            return <WorkspaceCard
              key={card.id}
              task={task}
              folded={card}
              activePanel={activePanel}
              detail={details.get(card.id)}
              tokens={work.find(w => w.id === card.id)?.tokens}
              members={uniqueMembers}
              agents={cardAgents}
              selected={chainSelected}
              expanded={chainExpanded}
              shells={cardShells}
              selecting={selecting}
              checked={!!checked[task.id]}
              triesOpen={!!triesOpen[task.id]}
              now={now}
              onCheck={() => setChecked(prev => ({ ...prev, [task.id]: !prev[task.id] }))}
              onSelect={() => onSelect(task)}
              onToggle={() => onToggle(task.id)}
              onSession={onSession}
              onShell={s => onShell(task, s)}
              onAgent={onAgent}
              onAttempt={(n, label) => onAttempt(task, n, label)}
              onToggleTries={() => setTriesOpen(prev => ({ ...prev, [task.id]: !prev[task.id] }))}
              onOpenTry={tryId => {
                const tryTask = tasks.find(t => t.id === tryId);
                if (tryTask) {
                  onSelect(tryTask);
                  onSession(tryTask);
                }
              }}
              dismissable={canDismissChain(
                card.chainIds
                  .map(chainId => tasks.find(row => row.id === chainId) ?? (chainId === card.id ? card.task : undefined))
                  .filter(Boolean) as OrganizeTask[],
                {
                  ...dismissCtx,
                  membersById: new Map(card.chainIds.map(chainId => {
                    const row = tasks.find(task => task.id === chainId) ?? (chainId === card.id ? card.task as ApiTask : undefined);
                    return [chainId, row ? membersFor(row as ApiTask) : []];
                  })),
                },
              )}
              onDismiss={() => queueDismiss([card])}
              onStop={async () => {
                if (!await dialogs.confirm("Stop this task? The output and changes are kept.", "Stop task", "Stop task")) return;
                try {
                  setActionError(undefined);
                  await api.call(work.some(w => w.id === task.id) || details.get(task.id)?.work ? "dispatch.stop" : "task.stop", { id: task.id, expect_rev: task.rev });
                  onReloadHistory();
                } catch (error) {
                  setActionError(error);
                }
              }}
              onRetry={async () => {
                try {
                  setActionError(undefined);
                  const detail = details.get(task.id) ?? await api.call<TaskDetail>("task.get", { id: task.id });
                  let tree: TraceTree | undefined;
                  if (detail.work) {
                    try {
                      tree = await api.call<TraceTree>("dispatch.tree", { id: task.id });
                    } catch (error) {
                      setActionError(error);
                      return;
                    }
                  }
                  const mod = await import("../failure/Failure");
                  setFailureView(() => mod.Failure);
                  setRetryTask({ task: detail, tree });
                } catch (error) {
                  setActionError(error);
                }
              }}
              onOpenResult={() => onSelect(task)}
            />;
          })}
        </section>
      ))}
      {loading && !organized.sections.length && <EmptyState title="Loading tasks" description="Fetching the workspace list." />}
      {noMatches && <div className="pc-workspace-list__empty">No task matches. Clear the search or pick another filter.</div>}
      {reallyEmpty && <EmptyState title="No tasks yet" description="Delegated work will show up here." />}
    </div>
    {showBulk && <div className="pc-workspace-list__bar" role="region" aria-label="Bulk task actions">
      <b>{selectedDismiss.ids.length} selected</b>
      {selectedDismiss.reason && <span className="pc-workspace-list__bar-reason">{selectedDismiss.reason}</span>}
      {selectedDismiss.ids.length > 0
        ? <Button size="sm" variant="primary" onClick={() => queueDismiss(folded.filter(card => selectedDismiss.ids.includes(card.id)))}>Dismiss</Button>
        : null}
    </div>}
    {showUndo && <div className="pc-workspace-list__bar" role="status">
      <span>{dismissUndoCopy(undoCount)}</span>
      <Button ref={undoButton} size="sm" onClick={() => {
        dismiss.undo();
        undoBarFocused.current = false;
        if (clearedSelection.current && (!selected || selected === clearedSelection.current)) onRestoreSelection?.(clearedSelection.current);
        // Undo removes this button; focus Select on the next frame once the bar is gone.
        requestAnimationFrame(() => selectButton.current?.focus());
      }}>Undo</Button>
    </div>}
    {dialogs.dialog}
    {retryTask && FailureView && <Dialog title="Retry task" close={() => setRetryTask(null)}>
      <FailureView task={retryTask.task} query={query} tree={retryTask.tree} reload={() => { setRetryTask(null); onReloadHistory(); }} retryOnly />
    </Dialog>}
  </div>;
}

function WorkspaceCard({
  task, folded, activePanel, detail, tokens, members, selected, expanded, shells, agents, selecting, checked, triesOpen, now, dismissable,
  onCheck, onSelect, onToggle, onSession, onShell, onAgent, onAttempt, onToggleTries, onOpenTry, onDismiss, onStop, onRetry, onOpenResult,
}: {
  task: ApiTask;
  folded: FoldedWorkspaceTask & { hideRepo: boolean };
  activePanel: string;
  detail?: TaskDetail;
  tokens?: TreeTokens | null;
  members: ApiTask[];
  selected: boolean;
  expanded: boolean;
  shells: TerminalRecord[];
  agents: AgentSession[];
  selecting: boolean;
  checked: boolean;
  triesOpen: boolean;
  now: number;
  dismissable: { ok: true } | { ok: false; reason: string };
  onCheck: () => void;
  onSelect: () => void;
  onToggle: () => void;
  onSession: (task: ApiTask) => void;
  onShell: (s: TerminalRecord) => void;
  onAgent: (s: AgentSession) => void;
  onAttempt: (n: number, label: string) => void;
  onToggleTries: () => void;
  onOpenTry: (id: string) => void;
  onDismiss: () => void;
  onStop: () => void;
  onRetry: () => void;
  onOpenResult: () => void;
}) {
  const narrow = useMedia(NARROW_MEDIA);
  const coarsePointer = useMedia("(pointer: coarse)");
  const compactStrip = narrow || coarsePointer;
  const node = folded.node;
  const title = node.title;
  const tone = node.attention !== "none" ? node.attention : node.state.tone;
  const status = node.attentionLabel ?? node.state.label;
  const attempts = detail?.attempts ?? [];
  const sessions = [
    ...agents.map(s => ({ id: `agent:${s.id}`, name: agentSessionLabel(s.executor, s.ordinal), agent: markAgent(s.executor), state: s.live ? "Live" : "Ended", shell: false, open: () => onAgent(s) })),
    ...(members.length ? members : task.executor ? [task] : []).map(member => ({
      id: `session:${member.id}`,
      name: executorLabel(member.executor),
      agent: markAgent(member.executor ?? "unknown"),
      state: member.state === "running" ? "Live" : member.state === "needs_input" ? "Needs input" : member.state === "queued" ? "Waiting" : "Ended",
      shell: false,
      open: () => onSession(member),
    })),
    ...shells.map(s => ({ id: s.id, name: `Your shell · ${s.title}`, state: s.live ? "Idle" : "Ended", agent: "shell", shell: true, open: () => onShell(s) })),
    ...attempts.slice(0, -1).map((a, n) => ({ id: `attempt:${task.id}:${n}`, name: `Attempt ${n + 1} · ${executorLabel(a.executor)}`, state: "Ended", agent: markAgent(a.executor), shell: false, open: () => onAttempt(n, `Attempt ${n + 1}`) })),
  ];
  const agent = markAgent(task.executor ?? node.agents[0] ?? "unknown");
  const agentName = agentInfo(agent).name;
  const measured = node.tokens ?? (() => {
    const value = tokenValue(tokens ?? detail?.tokens);
    return value === "Not recorded" ? undefined : /tokens$/i.test(value) ? value : `${value} tokens`;
  })();
  const age = task.updatedAt ? ago(task.updatedAt, now) : undefined;
  const remoteHost = node.host?.kind === "remote" ? node.host.name : undefined;
  const active = ["running", "queued", "needs_input"].includes(task.state);
  const failed = ["failed", "limit", "partial"].includes(task.state) || (task as { acceptanceState?: string }).acceptanceState === "failed";
  const stopped = task.state === "stopped" || failed;
  const done = ["done"].includes(task.state) && !failed;
  const menuItems = [
    ...(active ? [{ label: "Stop task", onSelect: () => { void onStop(); } }] : []),
    ...((failed || stopped) && !active ? [{ label: "Retry task", onSelect: () => { void onRetry(); } }] : []),
    ...(done && !active ? [{ label: "Open result", onSelect: onOpenResult }] : []),
    ...(dismissable.ok ? [{ label: "Dismiss task", onSelect: onDismiss }] : []),
  ];
  const toggle = <Button className="pc-workspace-session-toggle" variant="quiet" size="sm" aria-label={`${expanded ? "Collapse" : "Expand"} sessions for ${title}`} aria-expanded={expanded} onClick={onToggle}>
    <span>{sessions.length} {sessions.length === 1 ? "session" : "sessions"}</span><Icon name="chevron-down" />
  </Button>;
  const strip = sessionIconStrip(sessions.length, compactStrip ? 1 : 2);
  const moreSessions = `${strip.more} more ${strip.more === 1 ? "session" : "sessions"}`;
  const sessionIcons = !expanded && sessions.length > 0 ? (
    <span className="pc-workspace-session-icons">
      {sessions.slice(0, strip.show).map(s => (
        <Tooltip key={s.id} text={`${s.name} · ${s.state}`}>
          <IconButton className="pc-workspace-session-icon" size="sm" variant="quiet" aria-label={`${s.name} · ${s.state}`} onClick={s.open}>
            {s.shell ? <span aria-hidden="true">⌘</span> : <AgentMark agent={s.agent} size={16} />}
            <span aria-hidden="true" className={`pc-workspace-dot pc-workspace-dot--${s.state === "Live" ? "info" : "neutral"}${s.state === "Live" ? " pc-status-dot__dot--live" : ""}`} />
          </IconButton>
        </Tooltip>
      ))}
      {strip.more > 0 && (
        <span className="pc-workspace-session-more" title={moreSessions} aria-label={moreSessions}>
          +{strip.more}
        </span>
      )}
    </span>
  ) : null;

  return <article className={`pc-workspace-card pc-workspace-card--${tone}${selected ? " pc-workspace-card--selected" : ""}`}>
    <div className="pc-workspace-card__row">
      {selecting && <Checkbox aria-label={`Select ${title}`} checked={checked} onChange={onCheck} />}
      <Button className="pc-workspace-card__select" variant="quiet" aria-label={`Select task: ${title}`} aria-pressed={selected} onClick={() => workspaceCardPrimaryAction(selecting) === "toggle-check" ? onCheck() : onSelect()}>
        <span className="pc-workspace-card__heading">
          <span aria-hidden="true" className={`pc-workspace-dot pc-workspace-dot--${tone}${node.state.live ? " pc-status-dot__dot--live" : ""}`} />
          <span className="pc-workspace-card__title" title={title}>{title}</span>
        </span>
        <span className="pc-workspace-card__meta">
          {!folded.hideRepo && task.repo?.label && <span className="pc-workspace-repo" title={task.repo.label}>{task.repo.label}</span>}
          {!folded.hideRepo && task.repo?.label && <span aria-hidden="true">·</span>}
          {remoteHost && <span className="pc-workspace-host">{remoteHost}</span>}
          {remoteHost && <span aria-hidden="true">·</span>}
          <span className={`pc-workspace-card__status pc-workspace-card__status--${tone}`} title={status}>{status}</span>
          {measured && <span className="pc-workspace-card__tokens">{measured}</span>}
          {age && <span className="pc-workspace-card__age">{age}</span>}
        </span>
      </Button>
      {menuItems.length > 0 && (
        <span className="pc-workspace-card__more">
          <ActionMenu label={`More actions for ${title}`} items={menuItems} />
        </span>
      )}
    </div>
    <div className="pc-workspace-card__footer">
      {sessionIcons}
      <span className="pc-workspace-card__agent" title={agentName}>{agentName}</span>
      {folded.tries.length > 0 && (
        <Button variant="quiet" size="sm" className="pc-workspace-tries" aria-expanded={triesOpen} onClick={onToggleTries}>
          {folded.tries.length + 1} tries
        </Button>
      )}
      {toggle}
    </div>
    {triesOpen && folded.tries.map(tryRow => (
      <Button
        key={tryRow.id}
        variant="quiet"
        className={`pc-workspace-try pc-workspace-try--${tryRow.tone}`}
        aria-label={`${tryRow.tryLabel}: ${tryRow.title}`}
        onClick={() => onOpenTry(tryRow.id)}
      >
        <span aria-hidden="true" className={`pc-workspace-dot pc-workspace-dot--${tryRow.tone}`} />
        <AgentMark agent={tryRow.agent} size={16} />
        <span className="pc-workspace-try__label">{tryRow.tryLabel} · {tryRow.status}</span>
        <span className="pc-workspace-try__age">{tryRow.age}</span>
      </Button>
    ))}
    {expanded && <div className="pc-workspace-card__sessions pc-workspace-card__sessions--expanded">
      <div className="pc-workspace-session-rows">{sessions.map(s => (
        <Button key={s.id} className={`pc-workspace-session-row${activePanel === s.id ? " pc-workspace-session-row--selected" : ""}`} aria-pressed={activePanel === s.id} variant="quiet" onClick={s.open}>
          {s.shell ? <span aria-hidden="true">⌘</span> : <AgentMark agent={s.agent} size={16} />}
          <span>{s.name}</span>
          <span aria-hidden="true" className={`pc-workspace-dot pc-workspace-dot--${s.state === "Live" ? "info" : "neutral"}${s.state === "Live" ? " pc-status-dot__dot--live" : ""}`} />
          <span>{s.state}</span>
        </Button>
      ))}</div>
    </div>}
  </article>;
}
