import { z } from "zod";
import type { MethodDef } from "./protocol";

/** The plugin id grammar, the one definition. Tool, command, skill and kind names follow it, so none can contain `_`. */
export const PLUGIN_ID = /^[a-z0-9][a-z0-9-]{1,63}$/;
// One shared definition (`$ref`) keeps the generated Rust manifest types small (CRATE-3 budget).
export const pluginName = z.string().regex(PLUGIN_ID, "name is 2-64 lowercase letters, digits and hyphens").meta({ id: "pluginContributionName" });
/** At most this many `contributes.mcpTools` and, separately, `contributes.commands` per plugin. */
export const PLUGIN_CONTRIBUTION_MAX = 24;
/** The MCP name `plugin__<plugin-id>__<tool>` stays within the 64 characters MCP clients accept. */
export const PLUGIN_MCP_NAME_MAX = 64;
export const pluginMcpName = (pluginId: string, tool: string) => `plugin__${pluginId}__${tool}`;

export const MCP_TOOL_DESCRIPTION_MAX = 1024;
/** Tool and skill descriptions share one definition and one limit. */
export const pluginDescription = z.string().min(1).max(MCP_TOOL_DESCRIPTION_MAX).meta({ id: "pluginContributionDescription" });
export const COMMAND_SUMMARY_MAX = 256;
/** A declared input schema or argument schema, serialized. */
export const TOOL_SCHEMA_MAX_BYTES = 32 * 1024;
/**
 * Call payloads travel on one 1 MiB line (chunked results are not negotiated for these methods). Every limit below is
 * measured on the serialized (JSON-escaped) form, so a payload within the limits always fits the line, whatever
 * characters it holds; a payload over a limit is refused with an error and never dropped. Raw size is not the measure:
 * a control character escapes to six bytes.
 */
export const TOOL_INPUT_MAX_BYTES = 256 * 1024;
/** One text field of a result (a content block, `stdout`, `stderr`), serialized with its quotes. */
export const TOOL_OUTPUT_FIELD_MAX_BYTES = 128 * 1024;
/** A whole `mcpTool.call` result, serialized. */
export const TOOL_RESULT_MAX_BYTES = 512 * 1024;
/** The `argv` of one `command.run`, serialized. */
export const COMMAND_ARGV_MAX_BYTES = 256 * 1024;
export const TOOL_CONTENT_BLOCKS_MAX = 32;
export const COMMAND_ARGV_MAX = 64;
export const COMMAND_ARG_MAX = 4096;
/** Wall-clock deadline the host gives one tool or command call. */
export const TOOL_CALL_DEADLINE_MS = 60_000;

const utf8Bytes = (text: string) => Buffer.byteLength(text, "utf8");
const jsonBytes = (value: unknown) => utf8Bytes(JSON.stringify(value));
/** Text whose serialized form (JSON-escaped, with its quotes) is at most `maxBytes`. */
const boundedText = (maxBytes: number) => z.string().max(maxBytes).refine(text => jsonBytes(text) <= maxBytes, `at most ${maxBytes} bytes serialized`);
const pathText = z.string().min(1).max(4096);
const schemaObject = z.record(z.string(), z.json()).refine(value => jsonBytes(value) <= TOOL_SCHEMA_MAX_BYTES, `at most ${TOOL_SCHEMA_MAX_BYTES} bytes serialized`);
/** How deep objects and arrays may nest in a tool's `inputSchema`, the root object counting as level 1. */
export const TOOL_SCHEMA_DEPTH_MAX = 100;
export const SCHEMA_ASYNC_REASON = "inputSchema has no $async key";
export const SCHEMA_DEPTH_REASON = `inputSchema is nested at most ${TOOL_SCHEMA_DEPTH_MAX} levels deep`;
export const SCHEMA_KEY_REASON = "inputSchema property names have no control, line separator or direction characters";
export const SCHEMA_TEXT_REASON = "inputSchema strings other than titles, descriptions and example values have no control, line separator or direction characters";
/**
 * C0, DEL and C1 controls, the line and paragraph separators, and the direction marks, embeddings, overrides and isolates:
 * characters that break or reorder a line an agent reads. Rust's twin is `agent_text_char` (plugin-host contributions.rs).
 */
const AGENT_UNSAFE = /[\u0000-\u001f\u007f-\u009f\u061c\u200e\u200f\u2028\u2029\u202a-\u202e\u2066-\u2069]/;
/** Keywords whose values (at any depth inside them) are example or literal data that `cleanSchemaText` cleans for agents. */
export const SCHEMA_VALUE_KEYS: ReadonlySet<string> = new Set(["enum", "const", "default", "examples", "$comment"]);
/** Keywords whose object's keys are names a plugin chose (a property called `default`, say), not keywords. */
export const SCHEMA_NAME_MAPS: ReadonlySet<string> = new Set(["properties", "patternProperties", "$defs", "definitions", "dependentSchemas"]);
/** Keyword strings that `cleanSchemaText` cleans (or drops when deep). */
export const SCHEMA_TEXT_KEYS: ReadonlySet<string> = new Set(["title", "description"]);
/**
 * What is wrong with a schema's shape, found in one pass with its own stack (no recursion, so no depth can overflow it):
 * nesting past `TOOL_SCHEMA_DEPTH_MAX`, which every later recursive step (validation, serializing the tool list) would
 * choke on; otherwise a key (a property name, say) with a character that breaks or reorders a line, since keys reach
 * agents as written; otherwise such a character in a string that pacer does not clean when it lists the tool (anything
 * but a title, a description or a value under `SCHEMA_VALUE_KEYS`: `required`, `pattern`, `format`, `$ref`, `x-*`);
 * otherwise an `$async` key in any object, which makes a validator answer later with a promise. The walk tells keywords
 * from names and values exactly as `cleanSchemaText` does.
 */
export function schemaShapeProblem(schema: unknown): string | undefined {
  // `value`: inside a value keyword; `names`: the node's keys are names, not keywords.
  const pending: [unknown, number, boolean, boolean][] = [[schema, 1, false, false]];
  // The depth wins whatever the walk meets first: the other problems are noted and the walk goes on, because a caller
  // that passes such a schema to a recursive validator must not get one too deep for it.
  let async = false, key = false, text = false;
  while (pending.length) {
    const [node, depth, value, names] = pending.pop()!;
    if (node === null || typeof node !== "object") continue;
    if (depth > TOOL_SCHEMA_DEPTH_MAX) return SCHEMA_DEPTH_REASON;
    const array = Array.isArray(node);
    if (Object.hasOwn(node, "$async")) async = true;
    for (const [k, item] of Object.entries(node)) {
      if (!array && AGENT_UNSAFE.test(k)) key = true;
      const keyword = !value && !names && !array;
      const inValue = value || (keyword && SCHEMA_VALUE_KEYS.has(k));
      if (typeof item === "string") { if (!inValue && !(keyword && SCHEMA_TEXT_KEYS.has(k)) && AGENT_UNSAFE.test(item)) text = true; }
      else if (item !== null && typeof item === "object") pending.push([item, depth + 1, inValue, keyword && SCHEMA_NAME_MAPS.has(k)]);
    }
  }
  return key ? SCHEMA_KEY_REASON : text ? SCHEMA_TEXT_REASON : async ? SCHEMA_ASYNC_REASON : undefined;
}
/** Whether any object inside a schema has an `$async` key (within the depth a manifest allows). */
export const hasAsyncKey = (schema: unknown): boolean => schemaShapeProblem(schema) === SCHEMA_ASYNC_REASON;
const objectRootSchema = schemaObject
  .refine(value => value.type === "object", { error: "inputSchema is a JSON Schema whose root is type \"object\"" })
  .superRefine((value, ctx) => { const problem = schemaShapeProblem(value); if (problem) ctx.addIssue({ code: "custom", message: problem }); });

export const mcpToolContribution = z.object({
  name: pluginName,
  description: pluginDescription,
  inputSchema: objectRootSchema.describe("JSON Schema for the tool input. The root is `type: \"object\"`, as MCP clients require."),
}).strict();
export const mcpToolsContribution = z.array(mcpToolContribution).max(PLUGIN_CONTRIBUTION_MAX);

export const commandContribution = z.object({
  name: pluginName,
  summary: z.string().min(1).max(COMMAND_SUMMARY_MAX),
}).strict();
export const commandsContribution = z.array(commandContribution).max(PLUGIN_CONTRIBUTION_MAX);

/**
 * Who the host says is calling. Derived by the host from the transport; the plugin cannot set or widen it.
 * `executor` always carries the task and its working folder; `planner` carries no task; `user` carries neither
 * `taskId` nor `workdir`. `repo` is the repository folder when the host knows it.
 */
export const pluginCaller = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("user"), repo: pathText.optional() }).strict(),
  z.object({ kind: z.literal("planner"), workdir: pathText.optional(), repo: pathText.optional() }).strict(),
  z.object({ kind: z.literal("executor"), taskId: z.string().min(1).max(128), workdir: pathText, repo: pathText.optional() }).strict(),
]);
export type PluginCaller = z.infer<typeof pluginCaller>;

export const mcpToolCallParams = z.object({
  name: pluginName,
  input: z.json().refine(value => jsonBytes(value) <= TOOL_INPUT_MAX_BYTES, `at most ${TOOL_INPUT_MAX_BYTES} bytes serialized`),
  caller: pluginCaller,
}).strict();
export const mcpToolContentBlock = z.object({ type: z.literal("text"), text: boundedText(TOOL_OUTPUT_FIELD_MAX_BYTES) }).strict();
export const mcpToolCallResult = z.object({
  content: z.array(mcpToolContentBlock).max(TOOL_CONTENT_BLOCKS_MAX),
  isError: z.boolean(),
}).strict().refine(result => jsonBytes(result) <= TOOL_RESULT_MAX_BYTES, `the serialized result is at most ${TOOL_RESULT_MAX_BYTES} bytes`);

const argument = z.string().max(COMMAND_ARG_MAX).refine(value => !value.includes("\0"), "no NUL byte");
export const commandRunParams = z.object({
  name: pluginName,
  /** An argument vector, never a shell string (SEC-5). */
  argv: z.array(argument).max(COMMAND_ARGV_MAX).refine(argv => jsonBytes(argv) <= COMMAND_ARGV_MAX_BYTES, `at most ${COMMAND_ARGV_MAX_BYTES} bytes serialized`)
    .describe("The arguments as typed, never a shell string. The host passes them to the plugin unparsed; the plugin parses and validates them."),
  stdin: boundedText(TOOL_INPUT_MAX_BYTES).optional(),
  caller: pluginCaller,
}).strict();
export const commandRunResult = z.object({
  stdout: boundedText(TOOL_OUTPUT_FIELD_MAX_BYTES),
  stderr: boundedText(TOOL_OUTPUT_FIELD_MAX_BYTES),
  exitCode: z.number().int().min(0).max(255),
}).strict();

export type McpToolContribution = z.infer<typeof mcpToolContribution>;
export type CommandContribution = z.infer<typeof commandContribution>;

export type ContributionIssue = { path: (string | number)[]; message: string };

/** Manifest-level rules a per-field schema cannot express: unique names and the MCP name length. */
export function toolContributionIssues(pluginId: string, contributes: { mcpTools?: McpToolContribution[]; commands?: CommandContribution[] }): ContributionIssue[] {
  const issues: ContributionIssue[] = [];
  for (const point of ["mcpTools", "commands"] as const) {
    const seen = new Set<string>();
    contributes[point]?.forEach((item, index) => {
      if (seen.has(item.name)) issues.push({ path: ["contributes", point, index, "name"], message: `duplicate ${point === "mcpTools" ? "tool" : "command"} name ${item.name}` });
      seen.add(item.name);
      if (point === "mcpTools" && pluginMcpName(pluginId, item.name).length > PLUGIN_MCP_NAME_MAX)
        issues.push({ path: ["contributes", point, index, "name"], message: `the MCP name ${pluginMcpName(pluginId, item.name)} is over ${PLUGIN_MCP_NAME_MAX} characters` });
    });
  }
  return issues;
}

const method = (description: string, params: z.ZodTypeAny, result: z.ZodTypeAny, deadlineMs: number): MethodDef => ({ description, params, result, deadlineMs });
export const TOOL_METHODS: Record<string, MethodDef> = {
  "mcpTool.call": method(
    "Run one of the plugin's declared MCP tools. The host derives `caller` and exposes the tool as `plugin__<plugin-id>__<tool>`; the result is untrusted plugin content.",
    mcpToolCallParams, mcpToolCallResult, TOOL_CALL_DEADLINE_MS),
  "command.run": method(
    "Run one of the plugin's declared commands (`pacer x <plugin-id> <command>`). `argv` is an argument vector, never a shell string.",
    commandRunParams, commandRunResult, TOOL_CALL_DEADLINE_MS),
};
