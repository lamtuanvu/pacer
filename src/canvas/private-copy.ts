// A private folder that holds copies of files for one plugin call: 0700 folders and 0600 files, because the originals live in
// pacer's own data, which is never granted. The caller removes it with `dispose` when the call ends, however it ends. A
// folder is named after the process that made it, so one left by a process that was killed is removed by a later call
// (at most every SWEEP_EVERY_MS per prefix). A folder named before pids were (no `<pid>-`) is never touched.
import { chmodSync, copyFileSync, lstatSync, mkdirSync, mkdtempSync, readdirSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";

export interface PrivateFile {
  /** Below the folder, with `/` separators. */
  name: string;
  /** Copied from here, or written from `text`. */
  from?: string;
  text?: string;
  /** A source that has vanished (pruned meanwhile) is left out instead of failing the call. */
  optional?: boolean;
}

export const SWEEP_EVERY_MS = 10 * 60 * 1000;
const sweptAt = new Map<string, number>();
/** Forgets when each prefix was swept, so the next folder sweeps again (tests that move the clock). */
export function resetPrivateFolderSweeps(): void { sweptAt.clear(); }

/** Removes this user's folders of `prefix` in `root` whose process is gone. */
export function sweepPrivateFolders(root: string, prefix: string): void {
  let names: string[];
  try { names = readdirSync(root); } catch { return; }
  for (const name of names) {
    const pid = name.startsWith(prefix) && Number(/^([1-9]\d*)-/.exec(name.slice(prefix.length))?.[1]);
    if (!pid || pid === process.pid) continue;
    const path = join(root, name), st = lstatSync(path, { throwIfNoEntry: false });
    if (!st?.isDirectory() || st.uid !== process.getuid?.()) continue;
    try { process.kill(pid, 0); } catch (e) {
      if ((e as NodeJS.ErrnoException).code === "ESRCH") try { rmSync(path, { recursive: true, force: true }); } catch { /* the next process tries again */ }
    }
  }
}

export function privateFolder(prefix: string, files: readonly PrivateFile[], dirs: readonly string[] = []): { dir: string; dispose: () => void } {
  const root = realpathSync(tmpdir());
  const last = sweptAt.get(prefix);
  if (last === undefined || Date.now() - last >= SWEEP_EVERY_MS) { sweptAt.set(prefix, Date.now()); sweepPrivateFolders(root, prefix); }
  const dir = mkdtempSync(join(root, `${prefix}${process.pid}-`));
  const dispose = () => rmSync(dir, { recursive: true, force: true });
  try {
    chmodSync(dir, 0o700);
    for (const d of dirs) mkdirSync(join(dir, d), { recursive: true, mode: 0o700 });
    for (const file of files) {
      const path = join(dir, file.name);
      for (let d = dirname(path); d !== dir; d = dirname(d)) mkdirSync(d, { recursive: true, mode: 0o700 });
      try { if (file.from !== undefined) copyFileSync(file.from, path); else writeFileSync(path, file.text ?? ""); }
      catch (error) { if (file.optional && (error as { code?: string }).code === "ENOENT") continue; throw error; }
      chmodSync(path, 0o600);
    }
  } catch (error) { dispose(); throw error; }
  return { dir, dispose };
}
