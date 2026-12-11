/** How the service runs a plugin's MCP tools and commands for a caller it has identified (`src/api/ops-plugin-tools.ts`). */
import { CoreError, PluginReportedError } from "../core/errors";
import { stepByTaskLineage } from "../workflow/store";
import { readTask } from "../tasks/store";
import type { Ctx } from "../types";
import { CallAdmission } from "./admission";
import type { CallResources } from "./authority";
import { asExecutorCall } from "./executor-calls";
import { pluginRegistry } from "./index";
import { plannerToolPlugins } from "./tool-consent";
import {
  commandRunParams, mcpToolCallParams, pluginMcpName, SCHEMA_NAME_MAPS, SCHEMA_TEXT_KEYS, SCHEMA_VALUE_KEYS, TOOL_CALL_DEADLINE_MS,
  type CommandContribution, type McpToolContribution, type PluginCaller,
} from "./tools-protocol";
import { canvasResources, type ViewChoice } from "./canvas-grant";
import { hostGrant } from "../canvas/host-grant";
import { appendPluginLog } from "./host";
import { callerTrees, withTrees } from "./tree-grant";
import type { PluginManifest } from "./protocol";
import { terminalLine } from "../commands/terminal-text";

export interface ListedTool { name: string; plugin: string; tool: string; description: string; inputSchema: Record<string, unknown> }
export interface ToolResult { content: { type: "text"; text: string }[]; isError: boolean }
export interface CommandResult { stdout: string; stderr: string; exitCode: number }
/** `deadlineMs` shortens the protocol's deadline; it never extends it. */
export interface ToolCallOptions { signal?: AbortSignal; deadlineMs?: number }

/**
 * Tool and command calls wait for each other here, so a few that hang cannot fill the pool every plugin call shares.
 * One slot is kept for a plugin with no call running, so two plugins whose calls hang cannot take every slot.
 */
const admission = new CallAdmission(4, 16, "plugin tool call", 1);
/** At most this many of one plugin's calls hold a slot at once, so one busy or hung plugin leaves slots for the others. */
const PLUGIN_SLOTS = 2;
const perPlugin = new Map<string, CallAdmission>();
const pluginAdmission = (pluginId: string): CallAdmission => {
  let own = perPlugin.get(pluginId);
  if (!own) { own = new CallAdmission(PLUGIN_SLOTS, 16, `plugin ${pluginId} tool call`); perPlugin.set(pluginId, own); }
  return own;
};
const ERROR_TEXT_MAX = 2000;

const toolsOf = (manifest: PluginManifest) => (manifest.contributes.mcpTools ?? []) as McpToolContribution[];
const commandsOf = (manifest: PluginManifest) => (manifest.contributes.commands ?? []) as CommandContribution[];

/**
 * A plugin's text for an agent: one line, no control characters, and no direction marks either. `safeText` keeps
 * LRM/RLM for people's mixed-direction text; a tool's description has no need of them, and they can reorder what an
 * agent reads next to the plugin's mark.
 */
const agentLine = (text: string): string => terminalLine(text).replace(/[\u200E\u200F]/g, "");
/** How deep `title` and `description` text is cleaned and kept; deeper text is dropped, as no honest schema has it. */
const SCHEMA_TEXT_DEPTH = 64;
/**
 * A copy of the schema with every `title` and `description` string cleaned like the description, or dropped below
 * `SCHEMA_TEXT_DEPTH`, and every string inside an `enum`, `const`, `default`, `examples` or `$comment` value cleaned the
 * same way; nothing else changes. Keys and other strings are not rewritten: a manifest with such characters there is
 * refused (`SCHEMA_KEY_REASON`, `SCHEMA_TEXT_REASON`), by a walk that tells keywords, names and values apart as this one does. The walk uses its own stack, so no depth of schema can overflow it.
 */
export function cleanSchemaText(schema: unknown): unknown {
  if (schema === null || typeof schema !== "object") return schema;
  const root = structuredClone(schema) as Record<string, unknown>;
  // `value`: inside a value keyword, where every string is data an agent reads. `names`: the node's keys are names.
  const stack: [Record<string, unknown> | unknown[], number, boolean, boolean][] = [[root, 0, false, false]];
  while (stack.length) {
    const [node, depth, value, names] = stack.pop()!;
    for (const key of Object.keys(node)) {
      const item = (node as Record<string, unknown>)[key];
      const keyword = !value && !names && !Array.isArray(node);
      const inValue = value || (keyword && SCHEMA_VALUE_KEYS.has(key));
      if (typeof item === "string" && inValue) (node as Record<string, unknown>)[key] = agentLine(item);
      else if (keyword && SCHEMA_TEXT_KEYS.has(key) && typeof item === "string") {
        if (depth <= SCHEMA_TEXT_DEPTH) node[key] = agentLine(item); else delete node[key];
      } else if (item !== null && typeof item === "object") stack.push([item as Record<string, unknown>, depth + 1, inValue, keyword && SCHEMA_NAME_MAPS.has(key)]);
    }
  }
  return root;
}

/** The tools a session sees. A planner's are those of the plugins the person opted in. */
export function listedPluginTools(ctx: Ctx, session: PluginCaller["kind"]): ListedTool[] {
  const registry = pluginRegistry(ctx), optedIn = plannerToolPlugins(ctx);
  return registry.enabledManifests(ctx)
    .filter(manifest => session !== "planner" || optedIn.has(manifest.id))
    .flatMap(manifest => toolsOf(manifest).map(tool => ({
      name: pluginMcpName(manifest.id, tool.name), plugin: manifest.id, tool: tool.name,
      // One line: a line break would start text without the mark, and no control character reaches the agent. The schema's text too.
      description: `[plugin ${manifest.id}] ${agentLine(tool.description)}`, inputSchema: cleanSchemaText(tool.inputSchema) as Record<string, unknown>,
    })));
}

function enabledManifest(ctx: Ctx, pluginId: string): PluginManifest {
  const registry = pluginRegistry(ctx);
  const manifest = registry.enabledManifests(ctx).find(candidate => candidate.id === pluginId);
  if (manifest) return manifest;
  const known = registry.list(ctx).find(plugin => plugin.id === pluginId);
  if (!known) throw new CoreError("unknown_plugin", `unknown plugin ${pluginId}`);
  throw new CoreError("plugin_unavailable", `plugin ${pluginId} is ${known.state}`);
}

function unknownName(what: string, pluginId: string, name: string, known: { name: string }[]): never {
  const hint = known.length ? `It has: ${known.map(item => item.name).join(", ")}.` : `It has no ${what}s.`;
  throw new CoreError("not_found", `plugin ${pluginId} has no ${what} ${name}`, hint);
}

function assertOptedIn(ctx: Ctx, pluginId: string, caller: PluginCaller): void {
  if (caller.kind !== "planner" || plannerToolPlugins(ctx).has(pluginId)) return;
  throw new CoreError("not_allowed", `planner sessions may not call plugin ${pluginId}'s tools or commands`,
    `The person allows it in a terminal: pacer plugin tools ${pluginId} on`);
}

function assertParams<T>(schema: { safeParse(value: unknown): { success: true; data: T } | { success: false; error: { issues: { path: PropertyKey[]; message: string }[] } } }, value: unknown): T {
  const parsed = schema.safeParse(value);
  if (parsed.success) return parsed.data;
  const issue = parsed.error.issues[0];
  throw new CoreError("invalid_input", `${issue?.path.join(".") || "params"}: ${issue?.message ?? "invalid"}`);
}

/**
 * The directory trees this caller brings. A task on another machine is refused for every plugin. Trees are requested
 * only for a plugin that declares `fs.tree`: a directory that may not be granted must not fail the others.
 * A plugin that also declares `canvas.projects` gets the registered canvas projects instead (`canvas-grant.ts`): the
 * one its input names (`project`, or `--project` of a command), else the recent ones. Its executor caller reaches only the
 * projects inside its own worktree, and no other folder of it.
 */
async function callResources(ctx: Ctx, manifest: PluginManifest, caller: PluginCaller, project?: unknown, from?: unknown, boards?: readonly string[], choice: ViewChoice = {}): Promise<Granted> {
  const declared = (name: string) => manifest.capabilities.some(capability => capability.name === name);
  const task = caller.kind === "executor" ? readTask(ctx, caller.taskId) ?? undefined : undefined;
  const requests = caller.kind === "executor" ? callerTrees(ctx, caller, task) : [];
  if (!declared("fs.tree")) return { resources: undefined, dispose: () => {} };
  if (declared("canvas.projects")) {
    // `callerTrees` above has already refused a task on another machine.
    const notes: string[] = [];
    const resources = canvasResources(ctx, caller, task, project, notes, from, choice);
    for (const note of notes) appendPluginLog(ctx, manifest.id, "canvas", note);
    // The project the call names also brings the service's reports and approvals of it (read only copies that end with the call).
    // `canvasResources` has already refused a project the caller may not reach, an executor's included.
    if (typeof project === "string" && resources) {
      // canvasResources validated the explicit choice and granted that worktree. Only an identified
      // executor or a deliberately selected run/step supplies evidence to a build's publication gate.
      const taskId = caller.kind === "executor" ? caller.taskId
        : typeof choice.view === "string" && choice.view.startsWith("task:") ? choice.view.slice(5) : undefined;
      const sourceRunId = taskId ? stepByTaskLineage(ctx, taskId)?.runId
        : choice.view === undefined && typeof choice.run === "string" ? choice.run : undefined;
      return hostGrant(ctx, project, resources, { boards, sourceRunId });
    }
    return { resources, dispose: () => {} };
  }
  return { resources: withTrees(ctx, requests), dispose: () => {} };
}

/** The directory trees of one call and what removes the files behind them. */
interface Granted { resources: CallResources | undefined; dispose: () => void }

/** The value of a `--name value` or `--name=value` flag of a command's argv. */
export const flagOfArgv = (argv: readonly string[], name: string): string | undefined => {
  const joined = argv.find(arg => arg.startsWith(`--${name}=`));
  if (joined !== undefined) return joined.slice(name.length + 3);
  const at = argv.indexOf(`--${name}`);
  return at >= 0 ? argv[at + 1] : undefined;
};
/** The project a command's argv names: the value after `--project`. */
export const projectOfArgv = (argv: readonly string[]): string | undefined => flagOfArgv(argv, "project");

function call<T>(ctx: Ctx, pluginId: string, method: string, params: unknown, caller: PluginCaller, resources: CallResources | undefined, options: ToolCallOptions): Promise<T> {
  const deadlineAt = Date.now() + Math.min(options.deadlineMs ?? TOOL_CALL_DEADLINE_MS, TOOL_CALL_DEADLINE_MS);
  // The plugin's own limit first, then the shared pool: a call waiting behind its plugin's busy calls holds no shared slot.
  const run = () => pluginAdmission(pluginId).run(deadlineAt, own => admission.run(deadlineAt, signal => pluginRegistry(ctx).call<T>(ctx, pluginId, method, params,
    { deadlineMs: Math.max(1, deadlineAt - Date.now()), signal, ...(resources ? { resources } : {}) }), own, pluginId), options.signal);
  return caller.kind === "executor" ? asExecutorCall(ctx, pluginId, run) : run();
}

const errorText = (error: unknown) => (error instanceof Error ? error.message : String(error)).slice(0, ERROR_TEXT_MAX);

/**
 * Call one tool. Throws when the caller may not make this call or the call is not well formed (the input is not checked against the tool's schema: that is the plugin's). Once the plugin is asked, whatever
 * goes wrong (a timeout, an error reply, an oversized or malformed result) is a result with `isError`.
 */
export async function callPluginTool(ctx: Ctx, pluginId: string, name: string, input: unknown, caller: PluginCaller, options: ToolCallOptions = {}): Promise<ToolResult> {
  const manifest = enabledManifest(ctx, pluginId);
  // Before the tool is looked up, so a planner without the opt-in learns no tool names from the answer.
  assertOptedIn(ctx, pluginId, caller);
  if (!toolsOf(manifest).some(candidate => candidate.name === name)) unknownName("tool", pluginId, name, toolsOf(manifest));
  // The input goes to the plugin as sent. Checking it against the plugin's `inputSchema` is the plugin's work (ruling P3-R18):
  // the schema is its own text, a check would run it on the service's main thread, and no rule of pacer's rests on the answer.
  const params = assertParams(mcpToolCallParams, { name, input, caller });
  const named = input !== null && typeof input === "object" ? input as { project?: unknown; from?: unknown; run?: unknown; view?: unknown } : {};
  const named_ = input !== null && typeof input === "object" ? input as { board?: unknown; boards?: unknown } : {};
  const boards = Array.isArray(named_.boards) ? named_.boards.filter((b): b is string => typeof b === "string") : typeof named_.board === "string" ? [named_.board] : undefined;
  const granted = await callResources(ctx, manifest, caller, named.project, named.from, boards, { run: named.run, view: named.view });
  try {
    return await call<ToolResult>(ctx, pluginId, "mcpTool.call", params, caller, granted.resources, options);
  } catch (error) {
    if (options.signal?.aborted) throw error;
    const code = error instanceof CoreError ? error.code : "internal";
    return { content: [{ type: "text", text: `plugin ${pluginId} failed (${code}): ${errorText(error)}` }], isError: true };
  } finally { granted.dispose(); }
}

/** Run one command. A failure to run it throws; the command's own failure is its exit code. */
export async function runPluginCommand(ctx: Ctx, pluginId: string, name: string, argv: string[], stdin: string | undefined, caller: PluginCaller, options: ToolCallOptions = {}): Promise<CommandResult> {
  const manifest = enabledManifest(ctx, pluginId);
  // The same opt-in as for tools (ruling P3-R16): a skill can tell a planner to run `pacer x`, and a command is as much the plugin's say as a tool.
  assertOptedIn(ctx, pluginId, caller);
  if (!commandsOf(manifest).some(candidate => candidate.name === name)) unknownName("command", pluginId, name, commandsOf(manifest));
  const params = assertParams(commandRunParams, { name, argv, ...(stdin === undefined ? {} : { stdin }), caller });
  const listed = flagOfArgv(argv, "boards") ?? flagOfArgv(argv, "board");
  const granted = await callResources(ctx, manifest, caller, projectOfArgv(argv), flagOfArgv(argv, "from"), listed?.split(",").map(b => b.trim()).filter(Boolean),
    { run: flagOfArgv(argv, "run"), view: flagOfArgv(argv, "view") });
  try { return await call<CommandResult>(ctx, pluginId, "command.run", params, caller, granted.resources, options); }
  catch (error) {
    // An error the plugin sent is its own text: say whose, so `pacer x` does not print it as pacer's. pacer's own
    // (a deadline, the pool, a result it refused) already says what failed and stays as it is.
    if (error instanceof PluginReportedError && !options.signal?.aborted) throw new PluginReportedError(error.code, `plugin ${pluginId}: ${error.message}`, error.hint, error.data);
    throw error;
  } finally { granted.dispose(); }
}
