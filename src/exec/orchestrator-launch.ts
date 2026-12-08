import type { ProviderCfg } from "../config/strategy";
import { parseRunnerId } from "../config/runner-id";
import { headlessTurnPath, launchFor, resumeHeadlessFor, type Launch } from "./launch";

/** Claude Code headless is the only orchestrator resume this launch will issue. */
function provenOrchestratorResume(cfg: ProviderCfg): boolean {
  if (cfg.via === "opencode") return false;
  return (parseRunnerId(cfg.id)?.agent ?? cfg.id) === "claude-code";
}

/**
 * Launch an orchestrator turn on the planner runner's existing path.
 * A resumed Claude Code session uses `--resume`. A fresh Claude session is given
 * `--session-id`. Every other runner starts with no session id.
 */
export function planOrchestratorLaunch(
  cfg: ProviderCfg,
  session: { id: string; resume: boolean },
  prompt: string,
  workdir: string,
  dir: string,
  taskId: string,
): Launch {
  if (!provenOrchestratorResume(cfg)) return launchFor(cfg, prompt, workdir, dir, taskId);
  if (session.resume && headlessTurnPath(cfg) === "resume") {
    try {
      return resumeHeadlessFor(cfg, session.id, prompt, workdir, dir, taskId);
    } catch { /* this runner has no headless resume; assign the id on a fresh launch */ }
  }
  return launchFor(cfg, prompt, workdir, dir, taskId, session.id);
}
