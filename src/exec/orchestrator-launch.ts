import type { ProviderCfg } from "../config/strategy";
import { headlessTurnPath, launchFor, resumeHeadlessFor, type Launch } from "./launch";

/**
 * Launch an orchestrator turn on the planner runner's existing path.
 * A resumed session uses the headless resume argv (`--resume` / `exec resume`);
 * a fresh session assigns the stored id (`--session-id` where that runner has one).
 */
export function planOrchestratorLaunch(
  cfg: ProviderCfg,
  session: { id: string; resume: boolean },
  prompt: string,
  workdir: string,
  dir: string,
  taskId: string,
): Launch {
  if (session.resume && headlessTurnPath(cfg) === "resume") {
    try {
      return resumeHeadlessFor(cfg, session.id, prompt, workdir, dir, taskId);
    } catch { /* this runner has no headless resume; assign the id on a fresh launch */ }
  }
  return launchFor(cfg, prompt, workdir, dir, taskId, session.id);
}
