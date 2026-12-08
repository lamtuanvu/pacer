import type { HostClient } from "@pacer/plugin";
import { parseTokens, TokenError, type TokenSet } from "../system/tokens";
import { projectAccess, ToolError } from "./access";

export interface SystemSummary {
  tokens: TokenSet;
  files: { tokens: string; css: string | null; rules: string | null };
  components: { name: string; example: string }[];
  /** Stylesheets below `system/components/`. */
  styles: string[];
  rules: string | null;
  source: string | null;
  sourceHash: string | null;
}
export const SYSTEM_DIR = "system";

/** `system-read { project }`: the design system of a project, or `{ system: null }` when it has none. */
export async function systemRead(input: { project?: unknown }, host: HostClient): Promise<{ system: SystemSummary | null }> {
  const { project } = await projectAccess(host, input.project);
  const text = await project.read(`${SYSTEM_DIR}/tokens.json`);
  if (text === null) return { system: null };
  let tokens: TokenSet;
  try { tokens = parseTokens(JSON.parse(text)); }
  catch (error) { throw new ToolError(`system/tokens.json is not valid: ${error instanceof TokenError || error instanceof SyntaxError ? error.message : String(error)}`); }
  const entries = await project.list(`${SYSTEM_DIR}/components`);
  const components = entries.filter(e => e.kind === "file" && e.name.endsWith(".html")).map(e => ({ name: e.name.slice(0, -5), example: `${SYSTEM_DIR}/components/${e.name}` }));
  const styles = entries.filter(e => e.kind === "file" && e.name.endsWith(".css")).map(e => `${SYSTEM_DIR}/components/${e.name}`);
  const rules = await project.read(`${SYSTEM_DIR}/RULES.md`);
  let source: string | null = null, sourceHash: string | null = null;
  const index = await project.read("canvas.json");
  if (index !== null) try {
    const system = (JSON.parse(index) as { system?: { source?: unknown; sourceHash?: unknown } }).system;
    if (typeof system?.source === "string") source = system.source;
    if (typeof system?.sourceHash === "string") sourceHash = system.sourceHash;
  } catch { /* the index is the host's to validate */ }
  const css = await project.read(`${SYSTEM_DIR}/tokens.css`) !== null ? `${SYSTEM_DIR}/tokens.css` : null;
  return { system: { tokens, files: { tokens: `${SYSTEM_DIR}/tokens.json`, css, rules: rules === null ? null : `${SYSTEM_DIR}/RULES.md` }, components, styles, rules, source, sourceHash } };
}
