/** How the host grants directory trees to one plugin call (`fs.tree`). */
import * as fs from "node:fs";
import { isAbsolute, join, relative, resolve, sep } from "node:path";
import { CoreError } from "../core/errors";
import type { TaskRecord } from "../tasks/types";
import type { Ctx } from "../types";
import type { CallResources } from "./authority";
import { assertGrantable, openTreeDirectory, sameIdentity, treeParts, type TreeIdentity, type TreeResource } from "./capability-tree";
import type { PluginCaller } from "./tools-protocol";
import { CALL_TREES_MAX, type TreeMode } from "./tree-protocol";
import { WRITE_DIRECTORY } from "./write-native";

export interface TreeRequest {
  /** What the plugin sees, for example `worktree`. Unique within the call. */
  name: string;
  /** An absolute directory the host itself recorded: its real path, with no link in it. */
  root: string;
  /** A path below `root` that an agent or a file may have chosen: no link is followed and it cannot leave `root`. */
  path?: string;
  mode: TreeMode;
}

function denied(message: string): never { throw new CoreError("capability_denied", message); }

function issue(ctx: Pick<Ctx, "home" | "pacerHome">, request: TreeRequest): TreeResource {
  if (!/^[a-z0-9][a-z0-9-]{0,63}$/.test(request.name)) throw new CoreError("invalid_input", "tree name is 1-64 lowercase letters, digits and hyphens");
  const parts = treeParts(request.path ?? "");
  if (!isAbsolute(request.root)) return denied("a granted directory is an absolute path");
  const real = resolve(request.root), path = join(real, ...parts);
  let identity: TreeIdentity;
  try {
    const before = fs.lstatSync(real);
    if (!before.isDirectory()) return denied(`cannot grant ${real}: it is a link or not a directory`);
    const root = fs.openSync(real, WRITE_DIRECTORY);
    try {
      if (!sameIdentity(before, fs.fstatSync(root))) return denied(`cannot grant ${real}: it changed while it was checked`);
      const fd = openTreeDirectory(root, parts);
      try { const { dev, ino } = fs.fstatSync(fd); identity = { dev, ino }; } finally { fs.closeSync(fd); }
    } finally { fs.closeSync(root); }
    // No link above it either, and what was opened is still there.
    if (fs.realpathSync.native(path) !== path || !sameIdentity(identity, fs.lstatSync(path)))
      return denied(`cannot grant ${path}: a link leads there, or it changed while it was checked`);
  } catch (error) {
    if (error instanceof CoreError) throw error;
    return denied(`cannot grant ${path}: it is missing, a link or not a directory`);
  }
  if (Buffer.byteLength(path) > 4096) return denied("cannot grant a path over 4096 bytes");
  assertGrantable(ctx, path, identity);
  return { name: request.name, path, mode: request.mode, identity };
}

/**
 * Call resources with these directory trees added, for `PluginRegistry.call`'s `resources` option. The trees exist only
 * during that call, and only a plugin that declares (and is granted) `fs.tree` can use them. Throws when a directory may
 * not be granted. No request leaves `resources` as it is.
 */
export function withTrees(ctx: Pick<Ctx, "home" | "pacerHome">, requests: readonly TreeRequest[], resources?: CallResources): CallResources | undefined {
  if (!requests.length) return resources;
  const trees = [...resources?.trees ?? [], ...requests.map(request => issue(ctx, request))];
  if (trees.length > CALL_TREES_MAX) throw new CoreError("too_large", `a call gets at most ${CALL_TREES_MAX} directory trees`);
  if (new Set(trees.map(tree => tree.name)).size !== trees.length) throw new CoreError("invalid_input", "tree names are unique within a call");
  return { ...(resources ?? { reads: [], commands: [], stores: [] }), trees };
}

export type TreeTask = Pick<TaskRecord, "id" | "worktree" | "run" | "runClaim" | "remotePrepareIntent">;

/** Refuses a task that runs on another machine: its paths mean nothing here, so no plugin call is made for it. */
export function assertLocalTask(task: Omit<TreeTask, "id">): void {
  const folder = task.worktree ?? task.run?.workdir;
  if (task.run?.host || task.run?.remoteWorktree || task.runClaim?.host || task.remotePrepareIntent || (folder !== undefined && !isAbsolute(folder)))
    denied("the task runs on another machine, so its directory cannot be granted");
}

/**
 * The trees a caller brings to the call: a user or planner none, an executor the directory of its own task, read and
 * write. That is the whole worktree pacer made for the task, or else the folder the task works in. The latter can be
 * the user's own checkout: the executor already changes files there, so the plugin gets no more than its caller has.
 * Refuses a task that runs on another machine, whose paths mean nothing here.
 */
export function callerTrees(ctx: Pick<Ctx, "pacerHome">, caller: PluginCaller, task: TreeTask | undefined): TreeRequest[] {
  if (caller.kind !== "executor") return [];
  if (!task || task.id !== caller.taskId) return denied("that is another task's directory");
  const folder = task.worktree ?? task.run?.workdir;
  assertLocalTask(task);
  if (folder === undefined) return [];
  const inside = relative(join(ctx.pacerHome, "worktrees"), folder).split(sep);
  if (inside[0] === "..") return [{ name: "worktree", root: folder, mode: "read-write" }];
  // `<repository>/<task>` and maybe a folder of the worktree, which the executor could have replaced with a link.
  return [{ name: "worktree", root: fs.realpathSync.native(ctx.pacerHome), path: ["worktrees", ...inside.slice(0, 2)].join("/"), mode: "read-write" }];
}
