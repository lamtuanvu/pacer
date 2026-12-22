import { manifestSchema, type PluginManifest } from "@pacer/protocol-schema/plugin/protocol";
import raw from "../../crates/plugin-ops/bundled/pacer-design.json";

/** Data lives in crates/plugin-ops/bundled (one source for the TS and Rust hosts); the core knows kinds only through a plugin's `canvasCheck` contribution. */
export const manifest: PluginManifest = manifestSchema.parse(raw);

/** The design canvas kind: its workflows per variant count and the build-brief tool. */
export const DESIGN_KIND = raw.contributes.canvasCheck.kind;

/** The tools and, under the same names, the commands (`pacer x pacer-design <name>`). */
export const DESIGN_TOOLS = raw.contributes.mcpTools.map(tool => ({
  name: tool.name,
  description: tool.description,
  summary: raw.contributes.commands.find(command => command.name === tool.name)!.summary,
  properties: tool.inputSchema.properties as Record<string, unknown>,
  required: tool.inputSchema.required as readonly string[],
}));
