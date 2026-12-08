import type { Handler, HostClient } from "./index";

/** Who the host says is calling (protocol 1.13.0). The host derives it; a plugin cannot set or widen it. */
export type PluginCaller =
  | { kind: "user"; repo?: string }
  | { kind: "planner"; workdir?: string; repo?: string }
  | { kind: "executor"; taskId: string; workdir: string; repo?: string };

/** `contributes.mcpTools[]` entry. The MCP name is `plugin__<plugin-id>__<name>`, at most 64 characters. */
export interface McpToolDeclaration { name: string; description: string; inputSchema: Record<string, unknown> }
/** `contributes.commands[]` entry, run as `pacer x <plugin-id> <name>`. the host passes `argv` to the handler unparsed. */
export interface CommandDeclaration { name: string; summary: string }
/** `contributes.canvasCheck`: the canvas kind this plugin checks. `startWorkflow` is `<plugin-id>/<name>`; `handoffTool` is one of the manifest's `mcpTools`. */
export interface CanvasCheckDeclaration {
  kind: { id: string; title: string; startWorkflow?: string; handoffTool?: string };
}
/** `contributes.agentSkill`: at most 4 skills; `file` is a path inside the bundle holding a body of at most 32 KiB. */
export interface AgentSkillDeclaration {
  skills: { name: string; description: string; file: string }[];
}

export interface McpToolCallParams { name: string; input: unknown; caller: PluginCaller }
export interface McpToolCallResult { content: { type: "text"; text: string }[]; isError: boolean }
export type McpToolCallHandler = (params: McpToolCallParams, signal: AbortSignal, host: HostClient) => McpToolCallResult | Promise<McpToolCallResult>;

export interface CommandRunParams { name: string; argv: string[]; stdin?: string; caller: PluginCaller }
export interface CommandRunResult { stdout: string; stderr: string; exitCode: number }
export type CommandRunHandler = (params: CommandRunParams, signal: AbortSignal, host: HostClient) => CommandRunResult | Promise<CommandRunResult>;

export type CanvasViewport = "phone" | "tablet" | "desktop";
export type CanvasTheme = "light" | "dark";
export interface CanvasCheckParams {
  project: { id: string; name: string; kind?: string };
  board: { id: string; file: string; viewport?: CanvasViewport };
  /** The board's content hash; findings are keyed to it. */
  hash: string;
  projectPath: string;
  boardPath: string;
  assetsPath: string | null;
  /** One layout report per viewport and theme; empty when no renderer produced one. */
  reports: { path: string; viewport: CanvasViewport; theme: CanvasTheme }[];
}
/** `viewport` and `theme` name the report that raised the finding; absent when it holds for the board as such. */
export interface CanvasFinding { rule: string; severity: "block" | "warn" | "info"; message: string; selector?: string; viewport?: CanvasViewport; theme?: CanvasTheme }
export interface CanvasCheckResult { findings: CanvasFinding[] }
export type CanvasCheckHandler = (params: CanvasCheckParams, signal: AbortSignal, host: HostClient) => CanvasCheckResult | Promise<CanvasCheckResult>;

/** Typed `mcpTool.call` handler (host >= 1.13.0). Spread it into `handlers`; the manifest contributes `mcpTools`. `host.trees` are this call's directories. */
export function mcpToolCall(handler: McpToolCallHandler): Record<"mcpTool.call", Handler> {
  return { "mcpTool.call": (params, host, signal) => handler(params as McpToolCallParams, signal, host) };
}
/** Typed `command.run` handler (host >= 1.13.0). Spread it into `handlers`; the manifest contributes `commands`. */
export function commandRun(handler: CommandRunHandler): Record<"command.run", Handler> {
  return { "command.run": (params, host, signal) => handler(params as CommandRunParams, signal, host) };
}
/** Typed `canvas.check` handler (host >= 1.13.0). Spread it into `handlers`; the manifest contributes `canvasCheck`. */
export function canvasCheck(handler: CanvasCheckHandler): Record<"canvas.check", Handler> {
  return { "canvas.check": (params, host, signal) => handler(params as CanvasCheckParams, signal, host) };
}
