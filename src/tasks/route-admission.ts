// One admission basis for the queue drain and the direct runner.
// Strategy identity, tool qualification and the project allowlist are resolved
// together, then committed with the reservation, wait or settlement.
import type { Strategy } from "../config/strategy";
import { projectSnapshot } from "../core/project-policy";
import type { ProjectSelection } from "../engine/project-routing";
import type { Ctx } from "../types";
import type { EvidenceNeed } from "../workflow/schema";
import { goalForToolDecision, routeByRunnerTools, type ToolRouteDecision } from "../workflow/tool-route";
import type { TaskRecord } from "./types";

export interface RouteAdmissionBasis {
  /** Runner id, enablement, agent, account, host and tools. */
  fingerprint: string;
  repoKey: string;
  projectRev: number;
  selection: ProjectSelection | undefined;
  needs: readonly EvidenceNeed[];
  /** Set when the task has tool needs. Absent for ordinary routing. */
  decision?: ToolRouteDecision;
  /** Enabled runners that do not advertise every need. */
  toolExcluded: ReadonlySet<string>;
}

function runnerIdentity(strategy: Strategy) {
  return Object.values(strategy.runners).map(runner => ({
    id: runner.id,
    enabled: runner.enabled !== false,
    agent: runner.agent,
    account: runner.account,
    host: runner.host ?? "local",
    tools: [...(runner.tools ?? [])].sort(),
  })).sort((a, b) => a.id.localeCompare(b.id));
}

/** Resolve tools and the project allowlist against this strategy, not an earlier one. */
export function captureRouteAdmission(ctx: Ctx, strategy: Strategy, repoKey: string, needs: readonly EvidenceNeed[]): RouteAdmissionBasis {
  const snapshot = projectSnapshot(ctx, strategy, repoKey);
  const decision = needs.length
    ? routeByRunnerTools(needs, Object.values(strategy.runners).map(runner => ({
      id: runner.id, enabled: runner.enabled, tools: runner.tools,
    })))
    : undefined;
  const qualified = new Set(decision?.qualified ?? []);
  const toolExcluded = new Set(decision
    ? Object.values(strategy.runners).filter(runner => runner.enabled !== false && !qualified.has(runner.id)).map(runner => runner.id)
    : []);
  return {
    fingerprint: JSON.stringify(runnerIdentity(strategy)),
    repoKey,
    projectRev: snapshot.rev,
    selection: snapshot.selection,
    needs: [...needs],
    ...(decision ? { decision } : {}),
    toolExcluded,
  };
}

/** True when a fresh read still resolves to the same identity, tools and allowlist. */
export function routeAdmissionCurrent(ctx: Ctx, strategy: Strategy, basis: RouteAdmissionBasis): boolean {
  const again = captureRouteAdmission(ctx, strategy, basis.repoKey, basis.needs);
  const sameSelection = JSON.stringify(again.selection?.executors ?? null) === JSON.stringify(basis.selection?.executors ?? null)
    && JSON.stringify(again.selection?.references ?? null) === JSON.stringify(basis.selection?.references ?? null);
  return again.fingerprint === basis.fingerprint && again.projectRev === basis.projectRev && sameSelection;
}

/** Record the decision on a pick, a wait or a closed failure. A wait names who qualifies and drops a stale missing-tool note. */
export function applyRouteDecision(task: TaskRecord, basis: RouteAdmissionBasis, chosen: string | null): void {
  if (!basis.decision || !task.toolRoute) return;
  const missing = basis.decision.qualified.length > 0 ? [] : [...basis.decision.missing];
  task.toolRoute = {
    ...task.toolRoute,
    qualified: [...basis.decision.qualified],
    missing,
    chosen,
    why: basis.decision.why,
  };
  task.brief = { ...task.brief, goal: goalForToolDecision(task.brief.goal, { missing, why: basis.decision.why }) };
}
