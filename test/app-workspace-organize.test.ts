import { expect, test } from "bun:test";
import {
  FILTER_CHIPS,
  STATUS_SECTIONS,
  canDismissChain,
  canDismissTask,
  dismissExpectRev,
  filterChipCounts,
  foldRetryChains,
  matchesWorkspaceSearch,
  organizeWorkspaceTasks,
  sectionForBucket,
  selectedDismissableIds,
  sessionIconStrip,
  workspaceCardPrimaryAction,
  workspaceListKeepsTask,
  type OrganizeTask,
} from "../app/src/screens/workspace/organize";
import { ago } from "../src/view-model/time";
import { taskTree, type TaskNodeView } from "../src/view-model/task-tree";

const node = (id: string, bucket: TaskNodeView["bucket"], extra: Partial<TaskNodeView> = {}): TaskNodeView => ({
  id,
  title: extra.title ?? id,
  state: { tone: "neutral", live: bucket === "running", label: extra.state?.label ?? bucket },
  active: bucket === "running",
  attention: bucket === "needs" ? "warn" : "none",
  agents: [],
  bucket,
  meta: [],
  children: [],
  ...extra,
});

const task = (id: string, extra: Partial<OrganizeTask> = {}): OrganizeTask => ({
  id,
  state: "done",
  updatedAt: 100,
  goal: id,
  title: id,
  dismissed: false,
  executor: null,
  rev: 1,
  ...extra,
});

test("sectionForBucket maps TaskNodeView buckets onto status sections", () => {
  expect(sectionForBucket("needs")).toBe("needs");
  expect(sectionForBucket("running")).toBe("running");
  expect(sectionForBucket("stopped")).toBe("stopped");
  expect(sectionForBucket("accepted")).toBe("done");
  expect(sectionForBucket("other")).toBe("done");
});

test("STATUS_SECTIONS names match the Workspace layout copy", () => {
  expect(STATUS_SECTIONS.map(s => [s.key, s.name, s.dismissAll])).toEqual([
    ["needs", "Needs you", false],
    ["running", "Running", false],
    ["stopped", "Stopped or failed", true],
    ["done", "Done", true],
  ]);
});

test("FILTER_CHIPS match the Workspace filter copy", () => {
  expect(FILTER_CHIPS.map(c => [c.key, c.label])).toEqual([
    ["all", "All"],
    ["needs", "Needs you"],
    ["running", "Running"],
    ["stopped", "Stopped"],
  ]);
});

test("matchesWorkspaceSearch checks title, repo, #number and older chain ids without matching inside timestamp ids", () => {
  const row = { title: "PR 5114 arm timing", repo: "econ-v1/node", id: "t-20261130-233205-793b", chainIds: ["t-old-5114"] };
  expect(matchesWorkspaceSearch(row, "")).toBe(true);
  expect(matchesWorkspaceSearch(row, "arm")).toBe(true);
  expect(matchesWorkspaceSearch(row, "econ-v1")).toBe(true);
  expect(matchesWorkspaceSearch(row, "#5114")).toBe(true);
  expect(matchesWorkspaceSearch(row, "5114")).toBe(true);
  expect(matchesWorkspaceSearch(row, "missing")).toBe(false);
  expect(matchesWorkspaceSearch(row, "t-old-5114")).toBe(true);
  expect(matchesWorkspaceSearch({ title: "plain", id: "t-20261130-233205-793b" }, "#123")).toBe(false);
  expect(matchesWorkspaceSearch({ title: "Issue #123 follow-up", id: "t-20261130-233205-793b" }, "#123")).toBe(true);
  expect(matchesWorkspaceSearch({ title: "plain", id: "task-123" }, "#123")).toBe(true);
});

test("card ages use ago() so they read as relative durations with a unit", () => {
  expect(ago(100, 100)).toBe("0s ago");
  expect(ago(100, 140)).toBe("40s ago");
  expect(ago(100, 100 + 4 * 60)).toBe("4m ago");
  expect(ago(100, 100 + 2 * 3600)).toBe("2h ago");
  expect(ago(100, 100 + 3 * 86400)).toBe("3d ago");
});

test("foldRetryChains keeps one card, prefers live/needs/review heads, and labels earlier tries", () => {
  const original = task("orig", { state: "failed", updatedAt: 10, retriedBy: "retry", executor: "cursor" });
  const retry = task("retry", { state: "running", updatedAt: 50, retryOf: "orig", executor: "codex" });
  const alone = task("alone", { state: "done", updatedAt: 40 });
  const nodes = [node("orig", "stopped"), node("retry", "running"), node("alone", "accepted")];
  const folded = foldRetryChains([original, retry, alone], nodes, 100);
  expect(folded.map(f => f.id)).toEqual(["retry", "alone"]);
  expect(folded[0]!.tries.map(t => t.id)).toEqual(["orig"]);
  expect(folded[0]!.chainIds.sort()).toEqual(["orig", "retry"]);
  expect(folded[0]!.tries[0]).toMatchObject({
    status: expect.any(String),
    age: "1m ago",
    tryLabel: "Try 1",
    tone: expect.any(String),
    title: expect.any(String),
  });

  const liveAsk = task("live", { state: "needs_input", updatedAt: 5, executor: "codex" });
  const prefer = foldRetryChains([liveAsk], [node("live", "needs", { title: "Ask me" })], 100);
  expect(prefer[0]!.id).toBe("live");
});

test("foldRetryChains never folds unrelated tasks that share a title", () => {
  const a = task("a", { title: "Same title", state: "failed", updatedAt: 10 });
  const b = task("b", { title: "Same title", state: "done", updatedAt: 20 });
  const folded = foldRetryChains([a, b], [node("a", "stopped", { title: "Same title" }), node("b", "accepted", { title: "Same title" })], 100);
  expect(folded.map(f => f.id).sort()).toEqual(["a", "b"]);
});

test("filterChipCounts count folded cards before the active filter", () => {
  const items = [
    { id: "n", section: "needs" as const },
    { id: "r", section: "running" as const },
    { id: "s", section: "stopped" as const },
    { id: "d", section: "done" as const },
  ];
  expect(filterChipCounts(items)).toEqual({ all: 4, needs: 1, running: 1, stopped: 1 });
});

test("organizeWorkspaceTasks groups by status, hides empty sections, opens all while searching, collapses Done by default", () => {
  const rows = [
    { id: "n", section: "needs" as const, title: "Need", repo: "a/b", task: task("n", { state: "needs_input" }), node: node("n", "needs"), tries: [], chainIds: ["n"] },
    { id: "r", section: "running" as const, title: "Run", repo: "a/b", task: task("r", { state: "running" }), node: node("r", "running"), tries: [], chainIds: ["r"] },
    { id: "s", section: "stopped" as const, title: "Stop", repo: "a/b", task: task("s", { state: "stopped" }), node: node("s", "stopped"), tries: [], chainIds: ["s"] },
    { id: "d", section: "done" as const, title: "Done", repo: "a/b", task: task("d", { state: "done" }), node: node("d", "accepted"), tries: [], chainIds: ["d"] },
  ];
  const status = organizeWorkspaceTasks(rows, { groupBy: "status", filter: "all", query: "", collapsed: {} });
  expect(status.sections.map(s => [s.key, s.name, s.count, s.open, s.dismissAll])).toEqual([
    ["needs", "Needs you", 1, true, false],
    ["running", "Running", 1, true, false],
    ["stopped", "Stopped or failed", 1, true, true],
    ["done", "Done", 1, false, true],
  ]);
  expect(status.sections.find(s => s.key === "done")!.cards).toEqual([]);
  expect(status.empty).toBe(false);

  const searching = organizeWorkspaceTasks(rows, { groupBy: "status", filter: "all", query: "done", collapsed: { done: true } });
  expect(searching.sections).toHaveLength(1);
  expect(searching.sections[0]).toMatchObject({ key: "done", open: true, count: 1 });
  expect(searching.sections[0]!.cards.map(c => c.id)).toEqual(["d"]);

  const filtered = organizeWorkspaceTasks(rows, { groupBy: "status", filter: "running", query: "", collapsed: {} });
  expect(filtered.sections.map(s => s.key)).toEqual(["running"]);

  const project = organizeWorkspaceTasks(rows, { groupBy: "project", filter: "all", query: "", collapsed: {} });
  expect(project.sections.map(s => [s.key, s.name, s.count])).toEqual([["project:a/b", "a/b", 4]]);
  expect(project.sections[0]!.cards.every(c => c.hideRepo)).toBe(true);

  const nothing = organizeWorkspaceTasks(rows, { groupBy: "status", filter: "all", query: "zzz", collapsed: {} });
  expect(nothing.empty).toBe(true);
  expect(nothing.sections).toEqual([]);
});

test("organizeWorkspaceTasks leaves Done collapsed even when a selected id is present (auto-open is the list's job)", () => {
  const rows = [
    { id: "d", section: "done" as const, title: "Done", repo: "a/b", task: task("d"), node: node("d", "accepted"), tries: [], chainIds: ["d"] },
  ];
  const organized = organizeWorkspaceTasks(rows, { groupBy: "status", filter: "all", query: "", collapsed: {}, selectedIds: ["d"] });
  expect(organized.sections[0]).toMatchObject({ key: "done", open: false });
});

test("workspaceCardPrimaryAction toggles bulk check only while selecting", () => {
  expect(workspaceCardPrimaryAction(false)).toBe("open-task");
  expect(workspaceCardPrimaryAction(true)).toBe("toggle-check");
});

test("canDismissTask allows only settled tasks and explains why others cannot", () => {
  expect(canDismissTask(task("a", { state: "done" }))).toEqual({ ok: true });
  expect(canDismissTask(task("a", { state: "failed" }))).toEqual({ ok: true });
  expect(canDismissTask(task("a", { state: "stopped" }))).toEqual({ ok: true });
  expect(canDismissTask(task("a", { state: "running" })).ok).toBe(false);
  expect(canDismissTask(task("a", { state: "queued" })).ok).toBe(false);
  expect(canDismissTask(task("a", { state: "needs_input" })).ok).toBe(false);
  expect(canDismissTask(task("a", { state: "done", reviewRequest: { at: 1, note: "r" } })).ok).toBe(false);
  const blocked = canDismissTask(task("a", { state: "running" }));
  expect(blocked.ok).toBe(false);
  if (!blocked.ok) expect(blocked.reason).toMatch(/running|queued|settle/i);
});

test("canDismissChain requires every member, no live sessions/subtasks, and skips workflow-held tasks without rejecting others", () => {
  const done = task("done", { state: "done", rev: 3 });
  const older = task("older", { state: "failed", rev: 2, retriedBy: "done" });
  const held = task("held", { state: "done", rev: 4 });
  const live = task("live", { state: "done", rev: 5, activeAgentSessions: 1 });
  const parent = task("parent", { state: "done", rev: 6 });
  const nodes = new Map([
    ["done", node("done", "accepted")],
    ["older", node("older", "stopped")],
    ["held", node("held", "accepted")],
    ["live", node("live", "accepted", { active: true })],
    ["parent", node("parent", "accepted")],
    ["child", node("child", "running", { active: true })],
  ]);
  expect(canDismissChain([done, older], { nodes, membersById: new Map(), holdsTask: () => false })).toEqual({ ok: true });
  expect(canDismissChain([held], { nodes, membersById: new Map(), holdsTask: id => id === "held" }).ok).toBe(false);
  expect(canDismissChain([live], { nodes, membersById: new Map(), holdsTask: () => false }).ok).toBe(false);
  expect(canDismissChain([parent], {
    nodes,
    membersById: new Map([["parent", [task("child", { state: "running" })]]]),
    holdsTask: () => false,
  }).ok).toBe(false);
  const mixed = [done, held];
  expect(canDismissChain(mixed, { nodes, membersById: new Map(), holdsTask: id => id === "held" }).ok).toBe(false);
});

test("dismissExpectRev is passed only when every id shares one revision", () => {
  expect(dismissExpectRev([{ id: "a", rev: 2 }])).toBe(2);
  expect(dismissExpectRev([{ id: "a", rev: 2 }, { id: "b", rev: 2 }])).toBe(2);
  expect(dismissExpectRev([{ id: "a", rev: 2 }, { id: "b", rev: 3 }])).toBeUndefined();
  expect(dismissExpectRev([{ id: "a" }])).toBeUndefined();
});

test("selectedDismissableIds counts only visible dismissable cards and explains when none qualify", () => {
  const cards = [
    { id: "a", task: task("a", { state: "done" }), chainIds: ["a"], node: node("a", "accepted") },
    { id: "b", task: task("b", { state: "running" }), chainIds: ["b"], node: node("b", "running", { active: true }) },
  ];
  const ok = selectedDismissableIds(["a", "b"], cards, {
    nodes: new Map(cards.map(c => [c.id, c.node])),
    membersById: new Map(),
    holdsTask: () => false,
  });
  expect(ok.ids).toEqual(["a"]);
  expect(ok.reason).toMatch(/1|excluded|running|waiting|cannot/i);
  const none = selectedDismissableIds(["b"], cards, {
    nodes: new Map(cards.map(c => [c.id, c.node])),
    membersById: new Map(),
    holdsTask: () => false,
  });
  expect(none.ids).toEqual([]);
  expect(none.reason).toMatch(/none|settle|running/i);
});

test("headRank prefers unanswered needs_input without retriedBy, not superseded or failure attention", () => {
  const liveAsk = task("ask", { state: "needs_input", updatedAt: 10, executor: "codex" });
  const supersededAsk = task("old-ask", { state: "needs_input", updatedAt: 5, retriedBy: "newer", executor: "codex" });
  const newer = task("newer", { state: "done", updatedAt: 90, retryOf: "old-ask", executor: "cursor", review: { accepted: true, kind: null, note: null, at: 90 } as OrganizeTask["review"] });
  const failed = task("fail", { state: "failed", updatedAt: 80, executor: "codex" });
  // Failure attention puts the node in the needs bucket — that must not outrank a settled head.
  const nodes = [
    node("ask", "needs", { title: "Ask" }),
    node("old-ask", "needs", { title: "Old ask" }),
    node("newer", "accepted", { title: "Old ask" }),
    node("fail", "needs", { title: "Fail", attention: "bad", attentionLabel: "Failed", state: { tone: "bad", live: false, label: "Failed" }, active: false }),
  ];
  const prefer = foldRetryChains([supersededAsk, newer], [nodes[1]!, nodes[2]!], 100);
  expect(prefer[0]!.id).toBe("newer");
  const alone = foldRetryChains([failed], [nodes[3]!], 100);
  expect(alone[0]!.id).toBe("fail");
  const open = foldRetryChains([liveAsk], [nodes[0]!], 100);
  expect(open[0]!.id).toBe("ask");
});

test("failed/limit/partial tasks with their own attention stay dismissable; live/waiting/review/held/child attention block", () => {
  const failed = task("fail", { state: "failed", rev: 2 });
  const limit = task("limit", { state: "limit", rev: 3 });
  const partial = task("partial", { state: "partial", rev: 4 });
  const checks = task("checks", { state: "done", rev: 5, acceptanceState: "failed" } as OrganizeTask);
  const needs = task("needs", { state: "needs_input", rev: 6 });
  const supersededNeeds = task("old-needs", { state: "needs_input", rev: 7, retriedBy: "retry" });
  const review = task("review", { state: "done", rev: 8, reviewRequest: { at: 1, note: "r" } });
  const parent = task("parent", { state: "done", rev: 9 });
  const childFail = task("child", { state: "failed", rev: 10 });
  const nodes = new Map([
    ["fail", node("fail", "needs", { attention: "bad", attentionLabel: "Failed", active: false, state: { tone: "bad", live: false, label: "Failed" } })],
    ["limit", node("limit", "needs", { attention: "bad", attentionLabel: "Limit", active: false, state: { tone: "bad", live: false, label: "Limit" } })],
    ["partial", node("partial", "needs", { attention: "warn", attentionLabel: "Partial", active: false, state: { tone: "warn", live: false, label: "Partial" } })],
    ["checks", node("checks", "needs", { attention: "bad", attentionLabel: "Checks failed", active: false, state: { tone: "bad", live: false, label: "Checks failed" } })],
    ["needs", node("needs", "needs", { active: false })],
    ["old-needs", node("old-needs", "needs", { active: false })],
    ["review", node("review", "needs", { attention: "warn", attentionLabel: "Review", active: false })],
    ["parent", node("parent", "needs", { attention: "bad", attentionLabel: "Subtask: Failed", active: false })],
    ["child", node("child", "needs", { attention: "bad", attentionLabel: "Failed", active: false })],
  ]);
  const free = { nodes, membersById: new Map(), holdsTask: () => false };
  expect(canDismissChain([failed], free)).toEqual({ ok: true });
  expect(canDismissChain([limit], free)).toEqual({ ok: true });
  expect(canDismissChain([partial], free)).toEqual({ ok: true });
  expect(canDismissChain([checks], free)).toEqual({ ok: true });
  expect(canDismissChain([supersededNeeds], free)).toEqual({ ok: true });
  expect(canDismissChain([needs], free).ok).toBe(false);
  expect(canDismissChain([review], free).ok).toBe(false);
  expect(canDismissChain([parent], {
    nodes,
    membersById: new Map([["parent", [childFail]]]),
    holdsTask: () => false,
  }).ok).toBe(false);
  expect(canDismissChain([failed], { ...free, holdsTask: id => id === "fail" }).ok).toBe(false);
});

test("organizeWorkspaceTasks does not keep a selected section forced open after the person collapses it", () => {
  const rows = [
    { id: "d", section: "done" as const, title: "Done", repo: "a/b", task: task("d"), node: node("d", "accepted"), tries: [], chainIds: ["d"] },
  ];
  const collapsed = organizeWorkspaceTasks(rows, { groupBy: "status", filter: "all", query: "", collapsed: { done: true }, selectedIds: ["d"] });
  expect(collapsed.sections[0]).toMatchObject({ key: "done", open: false });
});

test("selectedDismissableIds explains excluded selected cards when some qualify", () => {
  const cards = [
    { id: "a", task: task("a", { state: "done" }), chainIds: ["a"], node: node("a", "accepted") },
    { id: "b", task: task("b", { state: "running" }), chainIds: ["b"], node: node("b", "running", { active: true }) },
  ];
  const mixed = selectedDismissableIds(["a", "b"], cards, {
    nodes: new Map(cards.map(c => [c.id, c.node])),
    membersById: new Map(),
    holdsTask: () => false,
  });
  expect(mixed.ids).toEqual(["a"]);
  expect(mixed.reason).toMatch(/1|excluded|running|settle|cannot/i);
});

test("an open messages.question blocks dismiss for chain members and children unless reviewed or stopped", () => {
  const asking = task("ask-msg", {
    state: "done",
    rev: 2,
    messages: { unreadForHuman: 1, question: { id: "m1", text: "Ship it?", at: 10 } },
  } as OrganizeTask);
  const reviewed = task("reviewed", {
    state: "done",
    rev: 3,
    review: { accepted: true, kind: null, note: null, at: 11 } as OrganizeTask["review"],
    messages: { unreadForHuman: 1, question: { id: "m2", text: "Old?", at: 9 } },
  } as OrganizeTask);
  const stopped = task("stopped", {
    state: "stopped",
    rev: 4,
    messages: { unreadForHuman: 1, question: { id: "m3", text: "Later?", at: 8 } },
  } as OrganizeTask);
  const parent = task("parent", { state: "done", rev: 5 });
  const childAsk = task("child-ask", {
    state: "done",
    rev: 6,
    messages: { unreadForHuman: 1, question: { id: "m4", text: "Child?", at: 7 } },
  } as OrganizeTask);
  const nodes = new Map([
    ["ask-msg", node("ask-msg", "accepted")],
    ["reviewed", node("reviewed", "accepted")],
    ["stopped", node("stopped", "stopped")],
    ["parent", node("parent", "accepted")],
    ["child-ask", node("child-ask", "accepted")],
    ["older", node("older", "stopped")],
  ]);
  const free = { nodes, membersById: new Map(), holdsTask: () => false };
  expect(canDismissTask(asking).ok).toBe(false);
  expect(canDismissChain([asking], free).ok).toBe(false);
  expect(canDismissChain([reviewed], free)).toEqual({ ok: true });
  expect(canDismissChain([stopped], free)).toEqual({ ok: true });
  const older = task("older", { state: "failed", rev: 1, retriedBy: "ask-msg" });
  expect(canDismissChain([asking, older], free).ok).toBe(false);
  expect(canDismissChain([parent], {
    nodes,
    membersById: new Map([["parent", [childAsk]]]),
    holdsTask: () => false,
  }).ok).toBe(false);
});

test("workspaceListKeepsTask hides dismissed needs_input once retriedBy supersedes it", () => {
  const liveAsk = task("live", { state: "needs_input", dismissed: true });
  const superseded = task("old", { state: "needs_input", dismissed: true, retriedBy: "newer" });
  const running = task("run", { state: "running", dismissed: true });
  const done = task("done", { state: "done", dismissed: true });
  expect(workspaceListKeepsTask(liveAsk)).toBe(true);
  expect(workspaceListKeepsTask(superseded)).toBe(false);
  expect(workspaceListKeepsTask(running)).toBe(true);
  expect(workspaceListKeepsTask(done)).toBe(false);
  expect(workspaceListKeepsTask(task("ok", { state: "done", dismissed: false }))).toBe(true);
});

test("subtask state checks always block the parent even when taskTree only indexes roots", () => {
  const now = 1_700_000_000;
  const parent = {
    id: "parent",
    goal: "Parent",
    title: "Parent",
    state: "done" as const,
    updatedAt: now - 60,
    dismissed: false,
    executor: null,
    rev: 9,
    review: { accepted: true, kind: null, note: null, at: now - 60 },
  };
  const runningChild = {
    id: "child-run",
    goal: "Child",
    title: "Child",
    state: "running" as const,
    updatedAt: now - 30,
    dismissed: false,
    executor: "codex",
    rev: 10,
    parentId: "parent",
  };
  const askingChild = {
    id: "child-ask",
    goal: "Ask",
    title: "Ask",
    state: "done" as const,
    updatedAt: now - 20,
    dismissed: false,
    executor: "codex",
    rev: 11,
    parentId: "parent",
    messages: { unreadForHuman: 1, question: { id: "m1", text: "Ship?", at: now - 20 } },
  };
  const roots = taskTree(
    { tasks: [parent, runningChild] as never[], attention: [] },
    { now },
  );
  // taskTree returns roots only — children live under roots[].children, not in a flat id map.
  expect(roots.map(n => n.id)).toEqual(["parent"]);
  expect(roots[0]!.children.map(n => n.id)).toEqual(["child-run"]);

  // State checks must not depend on the child appearing in the flat root map.
  expect(canDismissChain([parent as OrganizeTask], {
    nodes: new Map([["parent", node("parent", "accepted")]]),
    membersById: new Map([["parent", [runningChild as OrganizeTask]]]),
    holdsTask: () => false,
  }).ok).toBe(false);

  const askRoots = taskTree(
    { tasks: [parent, askingChild] as never[], attention: [] },
    { now },
  );
  expect(askRoots.map(n => n.id)).toEqual(["parent"]);
  expect(canDismissChain([parent as OrganizeTask], {
    nodes: new Map(askRoots.map(n => [n.id, n])),
    membersById: new Map([["parent", [askingChild as OrganizeTask]]]),
    holdsTask: () => false,
  }).ok).toBe(false);

  // Failed children still need a node for attention-only blocking; state alone does not.
  const failedChild = task("child-fail", { state: "failed", rev: 12 });
  expect(canDismissChain([task("parent-ok", { state: "done", rev: 9 })], {
    nodes: new Map([["parent-ok", node("parent-ok", "accepted")]]),
    membersById: new Map([["parent-ok", [failedChild]]]),
    holdsTask: () => false,
  })).toEqual({ ok: true });
  expect(canDismissChain([task("parent-ok", { state: "done", rev: 9 })], {
    nodes: new Map([
      ["parent-ok", node("parent-ok", "accepted")],
      ["child-fail", node("child-fail", "needs", { attention: "bad", attentionLabel: "Failed", active: false })],
    ]),
    membersById: new Map([["parent-ok", [failedChild]]]),
    holdsTask: () => false,
  }).ok).toBe(false);
});

test("sessionIconStrip caps visible icons and reports the overflow count", () => {
  expect(sessionIconStrip(0)).toEqual({ show: 0, more: 0 });
  expect(sessionIconStrip(1)).toEqual({ show: 1, more: 0 });
  expect(sessionIconStrip(2)).toEqual({ show: 2, more: 0 });
  expect(sessionIconStrip(3)).toEqual({ show: 2, more: 1 });
  expect(sessionIconStrip(6)).toEqual({ show: 2, more: 4 });
  expect(sessionIconStrip(6, 1)).toEqual({ show: 1, more: 5 });
});
