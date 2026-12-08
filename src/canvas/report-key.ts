// The key of a board's reports and checks: its content and the shared files it renders with. Apart from report.ts so
// the scan (which runs in the background worker too) can compare it without importing the report machinery.
import { createHash } from "node:crypto";
import { lstatSync, readdirSync } from "node:fs";
import { join, posix } from "node:path";
import { CoreError } from "../core/errors";
import type { Ctx } from "../types";
import { readIndexFile, resolveInProject } from "./files";
import { viewIndex } from "./store";

/** Part of every report's key: raise it when the same board would be reported differently. */
const REPORT_VERSION = 1;
const ASSET_FILES_MAX = 10_000;

/** What the shared files of a view look like now: each file's identity, size and change times, so a change always shows. */
function assetsDigest(root: string, dirs: Iterable<string>): string {
  const digest = createHash("sha256");
  let files = 0;
  const walk = (dir: string, rel: string) => {
    let names: string[];
    try { names = readdirSync(dir).sort(); } catch { return; }
    for (const name of names) {
      const path = join(dir, name), st = lstatSync(path, { bigint: true, throwIfNoEntry: false });
      if (st?.isDirectory()) walk(path, `${rel}/${name}`);
      else if (st?.isFile()) {
        if (++files > ASSET_FILES_MAX) throw new CoreError("too_large", `a board render is limited to projects with ${ASSET_FILES_MAX} shared files`);
        digest.update(JSON.stringify([`${rel}/${name}`, ...[st.ino, st.size, st.mtimeNs, st.ctimeNs].map(String)]));
      }
    }
  };
  for (const name of dirs) {
    const rel = posix.normalize(name.replace(/\\/g, "/")).replace(/\/+$/, "");
    if (!rel || rel === ".") continue; // never served (canvas-preview-routes.ts)
    let dir: string;
    try { dir = resolveInProject(root, rel); } catch { continue; }
    walk(dir, rel);
  }
  return digest.digest("hex");
}

/**
 * Computes keys for the boards of one project as it is now. The shared files of a view are walked once, however many
 * boards of that view ask, and not at all until one does.
 */
export function keyer(ctx: Ctx, projectId: string, rootOf: (view: string) => string | undefined): (view: string, file: string, hash: string) => string {
  const assets = new Map<string, string>();
  return (view, file, hash) => {
    let digest = assets.get(view);
    if (digest === undefined) {
      const root = rootOf(view);
      if (!root) throw new CoreError("not_found", `unknown view ${view}`);
      const read = readIndexFile(root), index = read.ok ? read.index : viewIndex(ctx, projectId, view);
      digest = assetsDigest(root, new Set([index?.assets ?? "system", "system"]));
      assets.set(view, digest);
    }
    return createHash("sha256").update(JSON.stringify([REPORT_VERSION, file, hash, digest])).digest("hex");
  };
}
