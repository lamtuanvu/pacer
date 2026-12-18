import { createHash } from "node:crypto";
import type { Sizes, TokenSet } from "./tokens";
import { adapterCssVars } from "./adapter-css-vars";
import { adapterPacer } from "./adapter-pacer";

/**
 * Read access to the folder a design system is extracted from. Paths are relative to that folder. The plugin never opens a
 * host path: the tools back this with a granted tree (`fs.tree`), the tests with a map.
 */
export interface SourceFiles {
  /** Names in a folder (`""` is the root), with their kind; `[]` when the folder is missing. */
  list(dir: string): Promise<{ name: string; kind: "file" | "directory" | "symlink" | "other" }[]>;
  /** A file's text, or null when it is missing. */
  read(path: string): Promise<string | null>;
}

export interface SourceRead {
  tokens: TokenSet;
  /** Component geometry that is not a scale; kept in tokens.json and tokens.css only. */
  sizes: Sizes;
  componentsCss: string | null;
  rules: string | null;
  /** Names the source holds that tokens.json cannot, so were left out. */
  skipped: string[];
}
export interface SourceAdapter {
  id: string;
  detect(files: SourceFiles): Promise<boolean>;
  /** The files `read` depends on, which `sourceHash` covers. */
  inputs(files: SourceFiles): Promise<string[]>;
  read(files: SourceFiles): Promise<SourceRead>;
}

/** In the order they are tried: pacer's own schema is exact, so it goes before the general one. */
export const ADAPTERS: readonly SourceAdapter[] = [adapterPacer, adapterCssVars];

export async function detectAdapter(files: SourceFiles): Promise<SourceAdapter | null> {
  for (const adapter of ADAPTERS) if (await adapter.detect(files)) return adapter;
  return null;
}

const sha = (text: string) => createHash("sha256").update(text).digest("hex");

/** A hash of everything the detected adapter reads from the source: it changes when a token, the component CSS or the rules do. Null when no adapter recognises the folder. */
export async function sourceHash(files: SourceFiles): Promise<string | null> {
  const adapter = await detectAdapter(files);
  if (!adapter) return null;
  const parts: string[] = [adapter.id];
  for (const path of [...await adapter.inputs(files)].sort()) parts.push(`${path}\0${sha(await files.read(path) ?? "")}`);
  return sha(parts.join("\n"));
}

/** A `SourceFiles` over a map of path to text; folders are implied by the paths. */
export function memoryFiles(entries: Record<string, string>): SourceFiles {
  return {
    async list(dir) {
      const prefix = dir ? `${dir.replace(/\/$/, "")}/` : "";
      const seen = new Map<string, "file" | "directory">();
      for (const path of Object.keys(entries).sort()) {
        if (!path.startsWith(prefix)) continue;
        const [name, ...rest] = path.slice(prefix.length).split("/") as [string, ...string[]];
        seen.set(name, rest.length ? "directory" : "file");
      }
      return [...seen].map(([name, kind]) => ({ name, kind }));
    },
    async read(path) { return Object.hasOwn(entries, path) ? entries[path]! : null; },
  };
}
