import type { AttentionItem } from "../../../../src/attention/types";
import { markAgent } from "../../../../src/view-model/agents";
import { holdsTask as attentionHoldsTask } from "../../../../src/view-model/run-gate";
import type { ClientTask } from "../../../../src/view-model/snapshot";
import type { TaskBucket, TaskNodeView } from "../../../../src/view-model/task-tree";
import { ago } from "../../../../src/view-model/time";
import type { Tone } from "../../../../src/view-model/words";

export type WorkspaceFilter = "all" | "needs" | "running" | "stopped";
export type WorkspaceGroupBy = "status" | "project";
export type StatusSectionKey = "needs" | "running" | "stopped" | "done";

export type OrganizeTask = Pick<
  ClientTask,
  "id" | "state" | "updatedAt" | "goal" | "title" | "fullTitle" | "dismissed" | "retryOf" | "retriedBy" | "executor" | "repo" | "reviewRequest" | "review" | "resolved" | "rev" | "activeAgentSessions"
> & {
  host?: string | null;
  acceptanceState?: string | null;
  acceptance?: { state?: string | null } | null;
  messages?: { unreadForHuman?: number; question?: { id: string; text: string; at: number } | null } | null;
};

/** Same rule as src/api/read-model/tasks.supersededTaskIds — kept here so the app bundle never imports the API read model. */
function supersededTaskIds(tasks: Pick<OrganizeTask, "id" | "retryOf" | "retriedBy" | "state" | "dismissed">[]): Set<string> {
  const activeRetries = tasks.filter(t => !t.dismissed && t.state !== "stopped");
  const ids = new Set(activeRetries.map(t => t.id));
  return new Set([
    ...tasks.filter(t => t.retriedBy && ids.has(t.retriedBy)).map(t => t.id),
    ...activeRetries.flatMap(t => t.retryOf ? [t.retryOf] : []),
  ]);
}

export interface RetryTryView {
  id: string;
  agent: string;
  status: string;
  age: string;
  updatedAt: number;
  tryLabel: string;
  tone: Tone;
  title: string;
}

export interface FoldedWorkspaceTask {
  id: string;
  task: OrganizeTask;
  node: TaskNodeView;
  tries: RetryTryView[];
  chainIds: string[];
  section: StatusSectionKey;
  title: string;
  repo?: string;
}

export interface OrganizeCard extends FoldedWorkspaceTask {
  hideRepo: boolean;
}

export interface OrganizeSection {
  key: string;
  name: string;
  count: number;
  open: boolean;
  dismissAll: boolean;
  cards: OrganizeCard[];
}

export const STATUS_SECTIONS: readonly { key: StatusSectionKey; name: string; dismissAll: boolean }[] = [
  { key: "needs", name: "Needs you", dismissAll: false },
  { key: "running", name: "Running", dismissAll: false },
  { key: "stopped", name: "Stopped or failed", dismissAll: true },
  { key: "done", name: "Done", dismissAll: true },
];

export const FILTER_CHIPS: readonly { key: WorkspaceFilter; label: string }[] = [
  { key: "all", label: "All" },
  { key: "needs", label: "Needs you" },
  { key: "running", label: "Running" },
  { key: "stopped", label: "Stopped" },
];

export function sectionForBucket(bucket: TaskBucket): StatusSectionKey {
  if (bucket === "needs") return "needs";
  if (bucket === "running") return "running";
  if (bucket === "stopped") return "stopped";
  return "done";
}

/** In Select mode the card primary control toggles the bulk checkbox; otherwise it opens the task. */
export function workspaceCardPrimaryAction(selecting: boolean): "toggle-check" | "open-task" {
  return selecting ? "toggle-check" : "open-task";
}

function idMatchesNumber(id: string, number: string): boolean {
  const lower = id.toLowerCase();
  const n = number.toLowerCase();
  return lower === n || lower.endsWith(`-${n}`) || lower.endsWith(`/${n}`) || lower.endsWith(`_${n}`);
}

export function matchesWorkspaceSearch(
  row: { title: string; repo?: string; id: string; chainIds?: readonly string[] },
  query: string,
): boolean {
  const q = query.trim().toLowerCase();
  if (!q) return true;
  const ids = [row.id, ...(row.chainIds ?? [])];
  const titleRepo = `${row.title} ${row.repo ?? ""}`.toLowerCase();
  if (q.startsWith("#")) {
    const number = q.slice(1).trim();
    if (!number) return true;
    if (titleRepo.includes(`#${number}`)) return true;
    if (titleRepo.split(/[^a-z0-9]+/).includes(number)) return true;
    return ids.some(id => idMatchesNumber(id, number));
  }
  if (titleRepo.includes(q)) return true;
  return ids.some(id => id.toLowerCase().includes(q));
}

function needsReview(task: OrganizeTask): boolean {
  return !!task.reviewRequest && !task.review && !task.resolved && !task.dismissed && !task.retriedBy;
}

/** Unanswered needs_input that has not been superseded by a retry. */
function needsUnansweredInput(task: OrganizeTask): boolean {
  return task.state === "needs_input" && !task.retriedBy;
}

function isLiveOrQueued(task: OrganizeTask, node?: TaskNodeView): boolean {
  return task.state === "running" || task.state === "queued" || !!task.activeAgentSessions || !!node?.active || node?.bucket === "running";
}

/** Open messages.question blocks dismiss until answered, unless the task is reviewed or stopped. */
function hasOpenMessageQuestion(task: OrganizeTask): boolean {
  if (!task.messages?.question) return false;
  if (task.state === "stopped" || task.review || task.resolved) return false;
  return true;
}

/** Workspace list keeps dismissed tasks only while they are still live (not superseded needs_input). */
export function workspaceListKeepsTask(task: OrganizeTask): boolean {
  if (!task.dismissed) return true;
  if (task.state === "running" || task.state === "queued") return true;
  if (needsUnansweredInput(task)) return true;
  if (task.activeAgentSessions) return true;
  return false;
}

export function canDismissTask(task: OrganizeTask): { ok: true } | { ok: false; reason: string } {
  if (task.state === "running" || task.state === "queued") {
    return { ok: false, reason: "Running and queued tasks stay until they settle." };
  }
  // Superseded needs_input no longer blocks — the newer try owns the conversation.
  if (needsUnansweredInput(task)) {
    return { ok: false, reason: "Answer the agent before dismissing this task." };
  }
  if (needsReview(task)) {
    return { ok: false, reason: "Review this result before dismissing it." };
  }
  if (hasOpenMessageQuestion(task)) {
    return { ok: false, reason: "Answer the open question before dismissing this task." };
  }
  if (task.activeAgentSessions) {
    return { ok: false, reason: "Live agent sessions stay until they end." };
  }
  return { ok: true };
}

export interface DismissChainContext {
  nodes: Map<string, TaskNodeView>;
  membersById: Map<string, readonly OrganizeTask[]>;
  holdsTask: (id: string) => boolean;
}

function childBlocksDismiss(child: OrganizeTask, childNode?: TaskNodeView): boolean {
  // State checks always apply — taskTree() only indexes roots, so children are often absent from the flat map.
  if (isLiveOrQueued(child, childNode)) return true;
  if (needsUnansweredInput(child) || needsReview(child) || hasOpenMessageQuestion(child)) return true;
  if (child.activeAgentSessions) return true;
  // Attention-only blocking still needs a concrete child node in the tree index.
  if (childNode && childNode.attention !== "none") return true;
  return false;
}

export function canDismissChain(
  chain: readonly OrganizeTask[],
  ctx: DismissChainContext,
): { ok: true } | { ok: false; reason: string } {
  if (!chain.length) return { ok: false, reason: "Nothing to dismiss." };
  for (const member of chain) {
    if (ctx.holdsTask(member.id)) {
      return { ok: false, reason: "A workflow review is waiting on this task." };
    }
    const base = canDismissTask(member);
    if (!base.ok) return base;
    const node = ctx.nodes.get(member.id);
    // Own failed/limit/partial/checks-failed attention puts the node in the needs bucket —
    // that alone must not block dismiss. Only live/waiting/review-pending/open-question work blocks.
    if (isLiveOrQueued(member, node) || needsUnansweredInput(member) || needsReview(member) || hasOpenMessageQuestion(member)) {
      return { ok: false, reason: "Live or waiting work stays until it settles." };
    }
    const members = ctx.membersById.get(member.id) ?? [];
    for (const child of members) {
      if (ctx.holdsTask(child.id) || childBlocksDismiss(child, ctx.nodes.get(child.id))) {
        return { ok: false, reason: "Live or waiting subtasks stay until they settle." };
      }
    }
  }
  return { ok: true };
}

/** Commit-time eligibility from the records supplied now (store or fresh list), never stale render refs. */
export function resolveDismissEligibility(
  ids: readonly string[],
  input: {
    tasks: readonly OrganizeTask[];
    nodes: Map<string, TaskNodeView>;
    membersById: Map<string, readonly OrganizeTask[]>;
    holdsTask?: (id: string) => boolean;
    attention?: readonly AttentionItem[];
  },
): { eligible: string[]; restored: string[]; reason?: string } {
  const byId = new Map(input.tasks.map(task => [task.id, task]));
  const holds = input.holdsTask ?? ((taskId: string) => attentionHoldsTask(input.attention, taskId));
  const restored: string[] = [];
  const eligible: string[] = [];
  const reasons = new Set<string>();
  const seen = new Set<string>();
  for (const id of ids) {
    if (seen.has(id)) continue;
    const seed = byId.get(id);
    if (!seed) {
      restored.push(id);
      reasons.add("A task is no longer available to dismiss.");
      continue;
    }
    const chainIds = new Set<string>([seed.id]);
    const walk = (task: OrganizeTask) => {
      for (const other of byId.values()) {
        if ((other.retryOf === task.id || other.retriedBy === task.id || task.retryOf === other.id || task.retriedBy === other.id) && !chainIds.has(other.id)) {
          chainIds.add(other.id);
          walk(other);
        }
      }
    };
    walk(seed);
    const chain = [...chainIds].map(chainId => byId.get(chainId)).filter(Boolean) as OrganizeTask[];
    for (const member of chain) seen.add(member.id);
    const check = canDismissChain(chain, {
      nodes: input.nodes,
      membersById: input.membersById,
      holdsTask: holds,
    });
    if (check.ok) eligible.push(...chain.map(member => member.id));
    else {
      restored.push(...chain.map(member => member.id));
      reasons.add(check.reason);
    }
  }
  return { eligible, restored, reason: reasons.size ? [...reasons].join(" ") : undefined };
}

/** Split ids into equal-revision groups so each dismiss call can pass a correct expect_rev. */
export function groupDismissByRevision(
  ids: readonly string[],
  revs: Record<string, number | undefined>,
): { ids: string[]; expect_rev?: number }[] {
  const groups = new Map<string, string[]>();
  for (const id of ids) {
    const rev = revs[id];
    const key = typeof rev === "number" && rev > 0 ? `r:${rev}` : "none";
    const list = groups.get(key) ?? [];
    list.push(id);
    groups.set(key, list);
  }
  return [...groups.entries()].map(([key, groupIds]) => (
    key === "none" ? { ids: groupIds } : { ids: groupIds, expect_rev: Number(key.slice(2)) }
  ));
}

export function dismissExpectRev(tasks: readonly { id: string; rev?: number }[]): number | undefined {
  const revs = tasks.map(task => task.rev).filter((rev): rev is number => typeof rev === "number" && rev > 0);
  if (!revs.length || revs.length !== tasks.length) return undefined;
  const first = revs[0]!;
  return revs.every(rev => rev === first) ? first : undefined;
}

export function selectedDismissableIds(
  selected: readonly string[],
  cards: readonly { id: string; task: OrganizeTask; chainIds: readonly string[]; node: TaskNodeView; chainTasks?: readonly OrganizeTask[] }[],
  ctx: DismissChainContext,
): { ids: string[]; reason?: string } {
  const visible = cards.filter(card => selected.includes(card.id));
  const ids = visible.filter(card => {
    const chain = card.chainTasks?.length ? card.chainTasks : [card.task];
    return canDismissChain(chain, {
      ...ctx,
      nodes: new Map([...ctx.nodes, [card.id, card.node]]),
    }).ok;
  }).map(card => card.id);
  const excluded = visible.length - ids.length;
  if (selected.length && !ids.length) {
    return { ids, reason: "None of the selected tasks can be dismissed until they settle." };
  }
  if (excluded > 0) {
    return {
      ids,
      reason: `${excluded} selected ${excluded === 1 ? "task is" : "tasks are"} still running or waiting, so ${excluded === 1 ? "it stays" : "they stay"} out of this dismiss.`,
    };
  }
  return { ids };
}

function tryStatus(task: OrganizeTask, node?: TaskNodeView): string {
  if (node?.attentionLabel) return node.attentionLabel;
  if (node?.state.label) return node.state.label;
  return task.state;
}

function tryTone(node?: TaskNodeView): Tone {
  if (!node) return "neutral";
  return node.attention !== "none" ? node.attention : node.state.tone;
}

function chainRoot(task: OrganizeTask, byId: Map<string, OrganizeTask>): OrganizeTask {
  let current = task;
  const seen = new Set<string>();
  while (current.retryOf && byId.has(current.retryOf) && !seen.has(current.id)) {
    seen.add(current.id);
    current = byId.get(current.retryOf)!;
  }
  return current;
}

function collectChain(root: OrganizeTask, byId: Map<string, OrganizeTask>): OrganizeTask[] {
  const out: OrganizeTask[] = [];
  const walk = (task: OrganizeTask) => {
    out.push(task);
    for (const next of byId.values()) {
      if (next.retryOf === task.id && !out.some(t => t.id === next.id)) walk(next);
    }
    if (task.retriedBy) {
      const next = byId.get(task.retriedBy);
      if (next && !out.some(t => t.id === next.id)) walk(next);
    }
  };
  walk(root);
  return out;
}

function headRank(task: OrganizeTask, node?: TaskNodeView): number {
  // needs_input outranks only while unanswered and not superseded by a retry.
  if (needsUnansweredInput(task)) return 300;
  if (task.state === "running" || task.state === "queued" || node?.bucket === "running" || node?.active || task.activeAgentSessions) return 200;
  if (needsReview(task)) return 100;
  return 0;
}

export function pickChainHead(chain: readonly OrganizeTask[], nodeById: Map<string, TaskNodeView>): OrganizeTask {
  return chain.slice().sort((a, b) => {
    const rank = headRank(b, nodeById.get(b.id)) - headRank(a, nodeById.get(a.id));
    if (rank) return rank;
    return b.updatedAt - a.updatedAt || a.id.localeCompare(b.id);
  })[0]!;
}

export function foldRetryChains(tasks: OrganizeTask[], nodes: TaskNodeView[], now: number): FoldedWorkspaceTask[] {
  const byId = new Map(tasks.map(t => [t.id, t]));
  const nodeById = new Map(nodes.map(n => [n.id, n]));
  const superseded = supersededTaskIds(tasks);
  const seen = new Set<string>();
  const folded: FoldedWorkspaceTask[] = [];

  for (const task of tasks) {
    if (seen.has(task.id)) continue;
    const root = chainRoot(task, byId);
    const chain = collectChain(root, byId).filter(t => byId.has(t.id));
    for (const member of chain) seen.add(member.id);
    if (chain.length === 1 && !chain[0]!.retryOf && !chain[0]!.retriedBy) {
      const alone = chain[0]!;
      const aloneNode = nodeById.get(alone.id);
      if (!aloneNode) continue;
      folded.push({
        id: alone.id,
        task: alone,
        node: aloneNode,
        tries: [],
        chainIds: [alone.id],
        section: sectionForBucket(aloneNode.bucket),
        title: aloneNode.title,
        repo: alone.repo?.label ?? aloneNode.repo,
      });
      continue;
    }
    // Prefer needs-input / running / review-pending members even when superseded by a newer try.
    const preferred = chain.filter(t => headRank(t, nodeById.get(t.id)) > 0);
    const candidates = preferred.length ? preferred : chain.filter(t => !superseded.has(t.id));
    const head = pickChainHead(candidates.length ? candidates : chain, nodeById);
    const headNode = nodeById.get(head.id);
    if (!headNode) continue;
    const ordered = chain.slice().sort((a, b) => a.updatedAt - b.updatedAt || a.id.localeCompare(b.id));
    const earlier = ordered
      .filter(t => t.id !== head.id)
      .map((t, index) => {
        const n = nodeById.get(t.id);
        const tryNumber = ordered.findIndex(member => member.id === t.id) + 1;
        return {
          id: t.id,
          agent: markAgent(t.executor ?? "unknown"),
          status: tryStatus(t, n),
          age: ago(t.updatedAt, now),
          updatedAt: t.updatedAt,
          tryLabel: `Try ${tryNumber || index + 1}`,
          tone: tryTone(n),
          title: n?.title ?? t.title ?? t.goal ?? t.id,
        };
      });
    folded.push({
      id: head.id,
      task: head,
      node: headNode,
      tries: earlier,
      chainIds: chain.map(t => t.id),
      section: sectionForBucket(headNode.bucket),
      title: headNode.title,
      repo: head.repo?.label ?? headNode.repo,
    });
  }

  return folded.sort((a, b) => b.task.updatedAt - a.task.updatedAt || a.id.localeCompare(b.id));
}

export function filterChipCounts(items: readonly { section: StatusSectionKey }[]): Record<WorkspaceFilter, number> {
  const counts: Record<WorkspaceFilter, number> = { all: items.length, needs: 0, running: 0, stopped: 0 };
  for (const item of items) {
    if (item.section === "needs") counts.needs += 1;
    else if (item.section === "running") counts.running += 1;
    else if (item.section === "stopped") counts.stopped += 1;
  }
  return counts;
}

export function organizeWorkspaceTasks(
  items: readonly FoldedWorkspaceTask[],
  opts: {
    groupBy: WorkspaceGroupBy;
    filter: WorkspaceFilter;
    query: string;
    collapsed: Record<string, boolean>;
    selectedIds?: readonly string[];
  },
): { sections: OrganizeSection[]; empty: boolean } {
  const matched = items.filter(item => matchesWorkspaceSearch(
    { title: item.title, repo: item.repo, id: item.id, chainIds: item.chainIds },
    opts.query,
  ));
  const visible = opts.filter === "all" ? matched : matched.filter(item => item.section === opts.filter);
  const searching = opts.query.trim().length > 0;
  const hideRepo = opts.groupBy === "project";
  // Selection no longer forces a section open — WorkspaceList opens once on selection change.

  if (!visible.length) return { sections: [], empty: true };

  if (opts.groupBy === "project") {
    const repos = [...new Set(visible.map(item => item.repo ?? "No project"))];
    const sections = repos.map(name => {
      const cards = visible.filter(item => (item.repo ?? "No project") === name).map(item => ({ ...item, hideRepo }));
      const key = `project:${name}`;
      const open = searching || !opts.collapsed[key];
      return { key, name, count: cards.length, open, dismissAll: false, cards: open ? cards : [] };
    }).filter(section => section.count > 0);
    return { sections, empty: !sections.length };
  }

  const sections: OrganizeSection[] = [];
  for (const def of STATUS_SECTIONS) {
    const cards = visible.filter(item => item.section === def.key).map(item => ({ ...item, hideRepo }));
    if (!cards.length) continue;
    const defaultCollapsed = def.key === "done";
    const open = searching || !(opts.collapsed[def.key] ?? defaultCollapsed);
    sections.push({
      key: def.key,
      name: def.name,
      count: cards.length,
      open,
      dismissAll: def.dismissAll,
      cards: open ? cards : [],
    });
  }

  return { sections, empty: !sections.length };
}

/** Cap the collapsed session-icon strip so many sessions cannot overflow the footer. */
export function sessionIconStrip(total: number, maxVisible = 2): { show: number; more: number } {
  const show = Math.max(0, Math.min(maxVisible, total));
  return { show, more: Math.max(0, total - show) };
}
