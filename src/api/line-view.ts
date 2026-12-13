/**
 * The status line's own view of `/v3/snapshot`. The line shows a count of what needs the person
 * and a planner meter; it keeps the narrower attention view it has always had: no LAN discovery
 * items, no workflow (run) attention, no `setup:connect`, and no setup row whose checklist item
 * is done. A private projection for one renderer, not a protocol surface.
 */
import { sortItems } from "../attention/rules";
import { legacySetup } from "../setup/v2";
import type { BudgetData } from "../link/envelope";
import { isDiscoveryItemId, isWorkflowAttentionItem } from "../link/outbox-index";
import type { SnapshotV3 } from "./read-model/types";

function budget(s: SnapshotV3): BudgetData | null {
  if (!s.planner) return null;
  // UNMETERED is a newer verdict; the line's budget block keeps showing OK for it.
  const verdict = (v: string) => v === "UNMETERED" ? "OK" : v;
  return {
    generatedAt: s.at, strategy: s.strategies.flatMap(x => typeof x !== "string" && x.active ? [x.name] : [])[0] ?? "default",
    planner: s.planner.runner, mode: s.planner.mode,
    providers: s.executors.map(e => {
      const a = s.accounts.find(a => a.name === e.account);
      return {
        ...(e.eligibility ? { eligibility: e.eligibility } : {}), id: e.id, agent: e.agent, account: e.account, verdict: verdict(a?.verdict ?? "UNKNOWN"),
        usedPct: e.usedPct, pacePct: e.pacePct, resetsAt: a?.resetsAt ?? null, window: a?.window ?? null,
        stale: e.rank === "planner" ? s.planner!.stale : false,
        ...(e.state === "blocked" ? { blockedReason: e.reason ?? e.sub } : {}), ...(e.state === "down" ? { brokenReason: e.reason ?? e.sub } : {}),
      };
    }),
    ranked: s.executors.filter(e => e.rank !== "planner" && e.enabled && e.eligibility?.state !== "ineligible" && ["ready", "busy"].includes(e.state))
      .sort((a, b) => Number(a.rank) - Number(b.rank)).map(e => ({ id: e.id, verdict: verdict(s.accounts.find(a => a.name === e.account)?.verdict ?? "UNKNOWN") })),
  };
}

export function toLineSnapshot(s: SnapshotV3) {
  const setup = legacySetup(s.setup);
  const { desktopUpdates: _desktopUpdates, runs: _runs, ...compatible } = s;
  const attention = sortItems(s.attention.flatMap(a => {
    if (a.id === "setup:connect" || isDiscoveryItemId(a.id) || isWorkflowAttentionItem(a)) return [];
    const id = a.id === "setup:planner" ? "setup:strategy" : a.id;
    const item = setup.items.find(i => `setup:${i.id}` === id);
    if (!item) return [a]; // Plugin reload notices are independent of the checklist.
    if (item.status === "done") return [];
    return [{ ...a, id, title: item.title }];
  }));
  const counts = { ...s.counts, attention: attention.length, problems: attention.filter(a => a.severity !== "decide").length, setupOpen: setup.open };
  return { ...compatible, setup, attention, counts, budget: budget(s) };
}
