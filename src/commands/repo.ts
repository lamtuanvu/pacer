// `pacer repo`: the repositories pacer knows. `add` registers a git repository by path, as starting a task in it would,
// so the app's repository pickers list it without a task having run there first.
import { resolve } from "node:path";
import { callOp } from "../api/ops";
import type { RepoRef } from "../api/read-model/types";
import type { Ctx } from "../types";
import type { Command, Result } from "./types";
import { commandArgs } from "./accounts";

export const REPO_USAGE = "repo list | add <path> [--json]   the repositories pacer knows; add registers a git repository";

export async function repoCmd(args: string[], ctx: Ctx): Promise<Result> {
  const [verb, ...rest] = args;
  try {
    const { pos, flags } = commandArgs(rest, [], ["json"]);
    if (verb === "add" && pos.length === 1) {
      const repo = await callOp(ctx, "repo.add", { path: resolve(pos[0]!) }) as RepoRef;
      return { code: 0, out: flags.json ? JSON.stringify(repo, null, 2) : `Added ${repo.label} (${repo.path})`, err: "" };
    }
    if (verb === "list" && pos.length === 0) {
      const repos = await callOp(ctx, "repo.list", {}) as RepoRef[];
      return { code: 0, out: flags.json ? JSON.stringify(repos, null, 2) : repos.map(r => `${r.label}  ${r.path}`).join("\n") || "No repositories yet. Add one with: pacer repo add <path>", err: "" };
    }
    return { code: 2, out: "", err: `usage: pacer ${REPO_USAGE}` };
  } catch (error) {
    return { code: 2, out: "", err: `pacer: ${error instanceof Error ? error.message : String(error)}` };
  }
}

export const COMMANDS: Command[] = [{ name: "repo", usage: REPO_USAGE, run: repoCmd }];
