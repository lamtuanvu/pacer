import { accessSync, constants, readFileSync, statSync } from "node:fs";
import { dirname, join } from "node:path";
import { loadStrategy } from "../config/strategy";
import { validateExecution, type ExecutionCfg } from "../config/execution";
import type { Ctx } from "../types";

/**
 * Shared Rust build output for task executors.
 *
 * Each task builds in its own worktree. A shared `CARGO_TARGET_DIR` (or `build.build-dir`) across worktrees of one
 * repository is unsafe: cargo gives a workspace crate the same artifact name in every checkout and decides freshness
 * from file modification times, so a checkout whose sources are older than another task's build links that task's
 * code without rebuilding. sccache keys its cache on file contents instead, so pacer points cargo at it
 * (`RUSTC_WRAPPER`) when it is installed: a new task reuses dependencies another task compiled, and parallel tasks
 * share the cache safely through the sccache server. Workspace crates built incrementally are not cached and stay
 * in the worktree's own `target/`, which pacer deletes when the task settles.
 */

/** Variables a user may already set to choose a compiler wrapper; pacer never overrides them. */
const WRAPPER_KEYS = ["RUSTC_WRAPPER", "CARGO_BUILD_RUSTC_WRAPPER"] as const;

function executable(path: string): boolean {
  try { return statSync(path).isFile() && (accessSync(path, constants.X_OK), true); }
  catch { return false; }
}

/** The first executable `bin` on `PATH`, or null. */
export function findOnPath(bin: string, path: string | undefined): string | null {
  for (const dir of (path ?? "").split(":")) {
    if (!dir.startsWith("/")) continue;
    const candidate = join(dir, bin);
    if (executable(candidate)) return candidate;
  }
  return null;
}

export function buildCacheEnabled(execution: Pick<ExecutionCfg, "buildCache">): boolean {
  return execution.buildCache !== false;
}

/** `execution.build_cache` from the active strategy; a missing or unreadable strategy keeps the default (on). */
export function buildCacheConfigured(ctx: Ctx): boolean {
  try { return buildCacheEnabled(validateExecution(loadStrategy(ctx).execution)); }
  catch { return true; }
}

/**
 * True when a cargo configuration file cargo would read for `repo` (the repository folder and its parents, then
 * CARGO_HOME) sets `rustc-wrapper`. An injected RUSTC_WRAPPER would override it, so pacer leaves it alone.
 */
export function cargoConfigSetsWrapper(env: Record<string, string | undefined>, repo?: string): boolean {
  const dirs: string[] = [];
  for (let dir = repo; dir && dir.startsWith("/"); dir = dirname(dir)) {
    dirs.push(join(dir, ".cargo"));
    if (dir === "/") break;
  }
  const cargoHome = env.CARGO_HOME ?? (env.HOME ? join(env.HOME, ".cargo") : undefined);
  if (cargoHome) dirs.push(cargoHome);
  return dirs.some(dir => ["config.toml", "config"].some(name => {
    try { return /^\s*(build\.)?rustc-wrapper\s*=/m.test(readFileSync(join(dir, name), "utf8")); }
    catch { return false; }
  }));
}

/**
 * Variables to add to an executor environment so cargo reuses compiled dependencies across tasks. Empty when the
 * setting is off, the environment or a cargo configuration file already names a compiler wrapper, or sccache is not on
 * the executor's `PATH`.
 */
export function buildCacheEnv(env: Record<string, string | undefined>, enabled: boolean, repo?: string): Record<string, string> {
  if (!enabled || WRAPPER_KEYS.some(key => env[key] !== undefined) || cargoConfigSetsWrapper(env, repo)) return {};
  const sccache = findOnPath("sccache", env.PATH);
  return sccache ? { RUSTC_WRAPPER: sccache } : {};
}

/** One attempt-log line describing the build cache an executor was given, or "" when none was added. */
export function buildCacheNote(added: Record<string, string>): string {
  return added.RUSTC_WRAPPER ? `build cache: Rust dependencies are shared across tasks through sccache (${added.RUSTC_WRAPPER})\n` : "";
}
