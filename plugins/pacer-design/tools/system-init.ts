import type { HostClient } from "@pacer/plugin";
import { tokensCss } from "../system/css";
import { DEFAULT_RULES, starterFiles } from "../system/rules";
import { detectAdapter, sourceHash } from "../system/source";
import { parseSizes, parseTokens, serializeTokens, TokenError, type Sizes, type TokenSet } from "../system/tokens";
import { DESIGN_KIND } from "../manifest";
import { projectAccess, ToolError, type Folder } from "./access";
import { SYSTEM_DIR } from "./system-read";

export type InitMode = "create" | "import" | "extract";
export interface InitInput { project?: unknown; mode?: unknown; from?: unknown; force?: unknown }
export interface InitResult { mode: InitMode; written: string[]; source?: string; sourceHash?: string; notes: string[] }

const jsonFile = (tokens: TokenSet, sizes: Sizes = {}) => `${JSON.stringify(serializeTokens(tokens, sizes), null, 2)}\n`;

/**
 * The folder a source is, as a path below the repository: what is recorded in canvas.json and what the host grants again on
 * the next call. `named` is the `from` of the call: a relative path, no `..`; the granted tree is that folder, or its parent
 * when `from` named a file (the host root path tells which).
 */
function sourceFolder(named: string, sourceRoot: string | null): string {
  if (named.startsWith("/") || /^[A-Za-z]:[\\/]/.test(named) || named.includes("\\")) throw new ToolError("from is a path below the repository, such as design/system or tokens/brand.json, not an absolute path");
  const parts = named.split("/").filter(part => part !== "" && part !== ".");
  if (!parts.length || parts.includes("..")) throw new ToolError("from is a path below the repository, without .. segments");
  const whole = parts.join("/");
  if (sourceRoot === null || sourceRoot.replaceAll("\\", "/").endsWith(`/${whole}`)) return whole;
  return parts.slice(0, -1).join("/") || whole;
}

/** Record (or clear) the linked source in `canvas.json` and give the project this plugin's kind when it names none, keeping every other field. */
async function recordSource(project: Folder, system: { source: string; sourceHash: string } | null): Promise<void> {
  const text = await project.read("canvas.json");
  if (text === null) throw new ToolError("the project has no canvas.json");
  let index: Record<string, unknown>;
  try { index = JSON.parse(text) as Record<string, unknown>; } catch { throw new ToolError("canvas.json is not valid JSON"); }
  if (system) index.system = system; else delete index.system;
  // The project is a design project: the plugin names its own kind, so the checks apply. A kind the file already names stays.
  if (typeof index.kind !== "string") index.kind = DESIGN_KIND.id;
  await project.write("canvas.json", `${JSON.stringify(index, null, 2)}\n`);
}

/**
 * `system-init { project, mode, from?, force? }`: write `system/tokens.json`, `tokens.css`, `components/` and `RULES.md`.
 * `create` writes a neutral starter. `import` reads a Design Tokens file (`from`). `extract` reads a design system source
 * (`from`, or the source the project already links) with the adapter that recognises it, and records `source` and
 * `sourceHash` in `canvas.json`. An existing `system/` is kept unless `force` is true.
 */
export async function systemInit(input: InitInput, host: HostClient): Promise<InitResult> {
  const mode = input.mode;
  if (mode !== "create" && mode !== "import" && mode !== "extract") throw new ToolError('mode is "create", "import" or "extract"');
  if (input.force !== undefined && typeof input.force !== "boolean") throw new ToolError("force is true or false");
  const from = input.from;
  if (from !== undefined && (typeof from !== "string" || !from.trim())) throw new ToolError("from is a path in the project's repository");
  const { project, source, sourceRoot } = await projectAccess(host, input.project);

  const existing = (await project.list(SYSTEM_DIR)).length > 0;
  if (!input.force && existing) throw new ToolError("system/ already exists; pass force: true to overwrite the files this writes");

  const files: Record<string, string> = {};
  const notes: string[] = [];
  let linked: { source: string; sourceHash: string } | null = null;
  try {
    if (mode === "create") Object.assign(files, starterFiles());
    else if (mode === "import") {
      if (typeof from !== "string") throw new ToolError("import needs from: the Design Tokens file to read");
      if (!source) throw new ToolError(`${from} is not available: it must be a file inside the project's repository`);
      const text = await source.read(from.split("/").filter(Boolean).pop()!);
      if (text === null) throw new ToolError(`${from} was not found`);
      const json: unknown = JSON.parse(text);
      // Component lengths (a system pacer wrote keeps them in `size`) go to both files, like extract's.
      const tokens = parseTokens(json), sizes = parseSizes(json);
      Object.assign(files, { "tokens.json": jsonFile(tokens, sizes), "tokens.css": tokensCss(tokens, sizes), "RULES.md": DEFAULT_RULES });
    } else {
      if (!source) throw new ToolError("extract needs a source: pass from (a folder in the project's repository) or link one first");
      const index = await project.read("canvas.json");
      const named = typeof from === "string" ? from : (JSON.parse(index ?? "{}") as { system?: { source?: unknown } }).system?.source;
      if (typeof named !== "string") throw new ToolError("extract needs a source: pass from");
      const adapter = await detectAdapter(source);
      if (!adapter) throw new ToolError(`no adapter recognises ${named}: it needs a tokens.json in pacer's schema, or css files with custom properties on :root`);
      const read = await adapter.read(source);
      if (read.skipped.length) notes.push(`left out of the system, because tokens.json cannot hold the name or value: ${read.skipped.join(", ")}`);
      Object.assign(files, { "tokens.json": jsonFile(read.tokens, read.sizes), "tokens.css": tokensCss(read.tokens, read.sizes), "RULES.md": read.rules ?? DEFAULT_RULES });
      if (read.componentsCss !== null) files["components/components.css"] = read.componentsCss;
      linked = { source: sourceFolder(named, sourceRoot), sourceHash: (await sourceHash(source))! };
    }
  } catch (error) {
    if (error instanceof TokenError) throw new ToolError(error.message);
    if (error instanceof SyntaxError) throw new ToolError(`the tokens file is not valid JSON: ${error.message}`);
    throw error;
  }

  const written: string[] = [];
  for (const [path, text] of Object.entries(files)) { await project.write(`${SYSTEM_DIR}/${path}`, text); written.push(`${SYSTEM_DIR}/${path}`); }
  await recordSource(project, linked);
  if (existing) notes.push("force overwrote the files this tool writes; it cannot delete, so files of the earlier system that this one does not write (such as components/*.html) are still there");
  return { mode, written, ...(linked ?? {}), notes };
}
