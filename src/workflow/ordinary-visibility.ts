import { isEngineOwnedKind } from "../tasks/engine-owned";

/**
 * The only ordinary-list visibility decision.
 * Engine-owned rows (orchestrate, workflow-root) win over a run-step mark.
 * Run steps stay in the client snapshot for the run view; engine-owned rows do not.
 * Direct reads by id are not this decision.
 */
export type OrdinaryVisibility = "ordinary" | "run-step" | "engine-owned";

export function ordinaryVisibility(task: {
  kind?: string | null;
  engineOwned?: boolean;
  runStep?: boolean;
}): OrdinaryVisibility {
  if (task.engineOwned === true || isEngineOwnedKind(task.kind)) return "engine-owned";
  if (task.runStep === true) return "run-step";
  return "ordinary";
}

/** Tasks screen, Dispatch ledger, inspector, repository scope, and ordinary lists. */
export function visibleOnOrdinarySurface(task: {
  kind?: string | null;
  engineOwned?: boolean;
  runStep?: boolean;
}): boolean {
  return ordinaryVisibility(task) === "ordinary";
}

/** Client snapshot membership: run steps stay, engine-owned rows do not. */
export function keptInClientSnapshot(task: {
  kind?: string | null;
  engineOwned?: boolean;
  runStep?: boolean;
}): boolean {
  return ordinaryVisibility(task) !== "engine-owned";
}
