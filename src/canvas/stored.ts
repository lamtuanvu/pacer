// Files the service stores per project and board (layout reports, pictures): a total size limit, and removal with a board or project.
import { lstatSync, readdirSync, rmSync } from "node:fs";
import { join } from "node:path";

/** Removes the oldest files under `dir` until the rest fit in `max` bytes; never `keep`. */
export function pruneBytes(dir: string, keep: string, max: number): void {
  const files: { path: string; size: number; at: number }[] = [];
  try {
    for (const name of readdirSync(dir, { recursive: true })) {
      const path = join(dir, String(name)), st = lstatSync(path, { throwIfNoEntry: false });
      if (st?.isFile()) files.push({ path, size: st.size, at: path === keep ? Infinity : st.mtimeMs });
    }
  } catch { /* another cleanup got there first */ }
  let total = 0;
  for (const f of files.sort((a, b) => b.at - a.at)) if ((total += f.size) > max && f.path !== keep) rmSync(f.path, { force: true });
}

/** Removes a project's files under `dir`, or those of one of its boards. */
export function forgetStored(dir: string, projectId: string, board = ""): void {
  try { rmSync(join(dir, projectId, board), { recursive: true, force: true }); } catch { /* pruneBytes gets them */ }
}
