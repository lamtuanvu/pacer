// A private folder that holds copies of files for one plugin call: 0700 folders and 0600 files, because the originals live in
// pacer's own data, which is never granted. The caller removes it with `dispose` when the call ends, however it ends.
import { chmodSync, copyFileSync, mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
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

export function privateFolder(prefix: string, files: readonly PrivateFile[], dirs: readonly string[] = []): { dir: string; dispose: () => void } {
  const dir = mkdtempSync(join(realpathSync(tmpdir()), prefix));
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
