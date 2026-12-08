/**
 * One Claude Code ask-mode turn over the CLI's stream-json CONTROL protocol (spec §3).
 * The host runs this inside `capability.process.spawn` (mode `claude-control`) so the per-turn
 * grant stays in the resolved environment and never reaches the plugin. Every tool call is decided
 * here fail-closed: allow only the exact `mcp__pacer__*` names the host passed; deny everything else.
 *
 * Wire shape (CLI `--input-format stream-json --output-format stream-json --permission-prompt-tool stdio`):
 * host→cli control_request (initialize, mcp_status, interrupt) and user messages;
 * cli→host control_response, can_use_tool control_request, and stream-json assistant/result/init events.
 */
import { randomUUID } from "node:crypto";
import { realpathSync } from "node:fs";
import { resolve } from "node:path";
import { createInterface } from "node:readline";
import type { ChildProcessWithoutNullStreams } from "node:child_process";
import type { AssistantHarness } from "./harness";
import { harnessResult } from "./harness-result";
import { cleanModels, contextFigure, type AssistantModel } from "./reported";

/** Kept here (not imported from ask-mode) to avoid a cycle; keep wording aligned with ASK_TOOLS_UNAVAILABLE. */
const TOOLS_UNAVAILABLE_NOTE =
  "[pacer] Your pacer read tools are unavailable in this session. Answer only from the digest and conversation; do not invent tool results.";

export const CLAUDE_CONTROL_PLAN_VERSION = 1 as const;

/**
 * Matches ask-mode's CONTROL identity + security belt (kept here to avoid an import cycle with
 * ask-mode / capability-spawn). Fail closed at issuance: identity alone is not enough.
 */
const CONTROL_PERMISSION_PROMPTS = "host";
const CONTROL_PERMISSION_PROMPT_TOOL = "stdio";
const CONTROL_PERMISSION_MODE = "dontAsk";
const CONTROL_ASK_SETTINGS = '{"disableAllHooks":true}';
const CONTROL_ALLOWED_PACER_TOOLS = "mcp__pacer__*";

function flagValue(argv: readonly string[], name: string): string | undefined {
  const eq = argv.find(a => a.startsWith(`${name}=`));
  if (eq) return eq.slice(name.length + 1);
  const at = argv.indexOf(name);
  return at >= 0 ? argv[at + 1] : undefined;
}

/** True when argv is a host-issued Claude CONTROL ask-mode command with the full security flag belt. */
export function isClaudeControlArgv(argv: readonly string[]): boolean {
  if (argv[0] !== "claude" || !argv.includes("-p")) return false;
  if (!argv.includes("--verbose")) return false;
  if (!argv.includes("--strict-mcp-config")) return false;
  // Do not require --safe-mode: on Claude 2.1.x it disables --mcp-config servers entirely.
  if (!argv.includes("--disable-slash-commands")) return false;
  if (!argv.includes("--include-hook-events")) return false;
  if (flagValue(argv, "--input-format") !== "stream-json") return false;
  if (flagValue(argv, "--output-format") !== "stream-json") return false;
  if (flagValue(argv, "--permission-prompt-tool") !== CONTROL_PERMISSION_PROMPT_TOOL) return false;
  if (flagValue(argv, "--permission-prompts") !== CONTROL_PERMISSION_PROMPTS) return false;
  if (flagValue(argv, "--permission-mode") !== CONTROL_PERMISSION_MODE) return false;
  if (flagValue(argv, "--settings") !== CONTROL_ASK_SETTINGS) return false;
  // Empty tools / setting-sources (host issues `--tools=` / `--setting-sources=`).
  if (flagValue(argv, "--tools") !== "") return false;
  if (flagValue(argv, "--setting-sources") !== "") return false;
  if (flagValue(argv, "--mcp-config") === undefined) return false;
  if (flagValue(argv, "--system-prompt-file") === undefined) return false;
  const disallowed = flagValue(argv, "--disallowedTools");
  if (disallowed === undefined || disallowed.length === 0) return false;
  // Digest-only omits --allowedTools; MCP turns must be exactly the pacer wildcard.
  const allowed = flagValue(argv, "--allowedTools");
  if (allowed !== undefined && allowed !== CONTROL_ALLOWED_PACER_TOOLS) return false;
  return true;
}

/** Host-issued Claude control plan on the pinned command's stdin (no grant values). */
export interface ClaudeControlPlan {
  v: typeof CLAUDE_CONTROL_PLAN_VERSION;
  prompt: string;
  /** Seeded transcript prompt when resume fails inside the driver (unused when the host issues a separate fallback pin). */
  fallbackPrompt?: string;
  /** Exact `mcp__pacer__*` names the host allowed for this turn. */
  allowedTools: string[];
  /** When false, skip MCP health and answer digest-only. */
  tools: boolean;
  permissionMode: string;
  cwd: string;
  expectVersion?: string;
  turnId?: string;
}

export interface ClaudeControlTurnResult {
  text: string;
  session?: string;
  usage: { input: number; output: number; cacheRead?: number; cacheWrite?: number; coverage: "measured" | "partial" | "unknown" };
  tools: { tool: string; status: string }[];
  toolsHealthy: boolean;
  error?: string;
  deltas: string[];
  /** The model list the CLI reported on `initialize`, validated. Absent when it reported none. */
  models?: AssistantModel[];
}

/** How long the figure request after the result may take; it never delays the answer past this. */
const CONTEXT_REQUEST_MS = 1500;

export interface ClaudeControlTurnHooks {
  onDelta?: (text: string) => void;
  /** Called at most once, after the result, with the CLI's own context figure. Setting it asks the CLI for one. */
  onContext?: (used: number, max: number) => void;
  contextTimeoutMs?: number;
  /**
   * Called at most once, at the result: the outcome is final. `answered` is true for an answer without an error, which
   * nothing retries. Returns the milliseconds left for asking the CLI anything more.
   */
  onSettled?: (answered: boolean) => number;
  signal?: AbortSignal;
}

type Json = Record<string, unknown>;

const isRecord = (v: unknown): v is Json => typeof v === "object" && v !== null && !Array.isArray(v);

/** Parse the host-issued Claude control plan from pinned stdin. */
export function parseClaudeControlPlan(stdin: string): ClaudeControlPlan | null {
  try {
    const plan = JSON.parse(stdin) as ClaudeControlPlan;
    if (plan?.v !== CLAUDE_CONTROL_PLAN_VERSION || typeof plan.prompt !== "string") return null;
    if (!Array.isArray(plan.allowedTools) || typeof plan.tools !== "boolean") return null;
    if (typeof plan.permissionMode !== "string" || typeof plan.cwd !== "string") return null;
    if (plan.allowedTools.some(t => typeof t !== "string")) return null;
    return plan;
  } catch {
    return null;
  }
}

/** True when the tool name is one of the exact host-passed pacer MCP tools. */
export function isAllowedPacerTool(allowed: readonly string[], name: string): boolean {
  return allowed.includes(name);
}

function mcpServersFromStatus(response: unknown): { name: string; status: string }[] {
  if (Array.isArray(response)) {
    return response.flatMap(s => {
      if (!isRecord(s) || typeof s.name !== "string") return [];
      return [{ name: s.name, status: typeof s.status === "string" ? s.status : "unknown" }];
    });
  }
  if (!isRecord(response)) return [];
  const listed = response.mcpServers ?? response.servers ?? response.mcp_servers;
  if (!Array.isArray(listed)) return [];
  return listed.flatMap(s => {
    if (!isRecord(s) || typeof s.name !== "string") return [];
    return [{ name: s.name, status: typeof s.status === "string" ? s.status : "unknown" }];
  });
}

/** Normalize a Claude MCP tool name to the host's `mcp__pacer__*` form. */
function normalizeMcpToolName(raw: unknown): string | null {
  if (typeof raw === "string" && raw) {
    return raw.startsWith("mcp__") ? raw : `mcp__pacer__${raw}`;
  }
  if (isRecord(raw) && typeof raw.name === "string" && raw.name) {
    return raw.name.startsWith("mcp__") ? raw.name : `mcp__pacer__${raw.name}`;
  }
  return null;
}

/**
 * Fail closed: pacer must be the only connected server, and every expected tool name must be
 * present in the status payload. Real Claude nests tools under `mcpServers[].tools` as bare
 * names (`snapshot`); fixtures may also put `mcp__pacer__*` strings on the top-level `tools`.
 * A bare server list without tools cannot confirm the tool set when `allowedTools` is non-empty.
 */
export function mcpStatusHealthy(
  response: unknown,
  allowedTools: readonly string[],
): boolean {
  const servers = mcpServersFromStatus(response);
  if (servers.length !== 1) return false;
  const pacer = servers[0]!;
  if (pacer.name !== "pacer" || pacer.status !== "connected") return false;
  if (!isRecord(response)) return allowedTools.length === 0;
  let tools = response.tools ?? response.toolNames;
  if (tools === undefined) {
    const listed = response.mcpServers ?? response.servers ?? response.mcp_servers;
    const server = Array.isArray(listed) ? listed.find(s => isRecord(s) && s.name === "pacer") : undefined;
    tools = isRecord(server) ? server.tools ?? server.toolNames : undefined;
  }
  if (tools === undefined) return allowedTools.length === 0;
  if (!Array.isArray(tools)) return false;
  const names = tools.map(normalizeMcpToolName).filter((n): n is string => !!n);
  if (names.length !== allowedTools.length) return false;
  const want = new Set(allowedTools);
  const have = new Set(names);
  return names.every(n => want.has(n)) && allowedTools.every(n => have.has(n));
}

function samePathLoose(a: string, b: string): boolean {
  if (a === b || resolve(a) === resolve(b)) return true;
  try { return realpathSync(a) === realpathSync(b); } catch { return false; }
}

/**
 * Plugins compiled into the Claude CLI itself (`path: "builtin"`, source `<name>@builtin`) carry the
 * CLI's own trust. Their names change between releases (2.1.281 `agents-md@builtin`, 2.1.332
 * `cc-plugin-agents-md@builtin` plus privacy and plugin-authoring), so match the builtin marker, not a
 * name list. Anything a plugin could add (tools, MCP servers, slash commands, skills) is checked separately.
 */
export function pluginsAllowed(plugins: unknown[]): boolean {
  return plugins.every(plugin => {
    if (!isRecord(plugin)) return false;
    return typeof plugin.source === "string"
      && /^[a-z0-9][a-z0-9-]*@builtin$/.test(plugin.source)
      && plugin.path === "builtin";
  });
}

function sameToolSet(listed: string[], expected: string[]): boolean {
  if (listed.length !== expected.length) return false;
  const want = new Set(expected);
  return listed.every(name => want.has(name));
}

/**
 * Drive one Claude stream-json CONTROL session on an already-spawned child. Pin stdin is the plan
 * (host metadata), not bytes for the child: the child's stdin is control + user stream-json frames.
 */
export async function runClaudeControlTurn(
  child: ChildProcessWithoutNullStreams,
  plan: ClaudeControlPlan,
  hooks: ClaudeControlTurnHooks = {},
): Promise<ClaudeControlTurnResult> {
  const tools: ClaudeControlTurnResult["tools"] = [];
  const deltas: string[] = [];
  const textParts: string[] = [];
  /** What onDelta has shown so far: the partial-message deltas, then any whole block that came without them. */
  let streamed = "";
  /** Per API message: the text of its whole blocks, and of its deltas, so deltas that come after their block are not shown twice. */
  const wholeText = new Map<string, string>(), deltaText = new Map<string, string>();
  const stream = (text: string) => {
    streamed += text;
    deltas.push(text);
    hooks.onDelta?.(text);
  };
  let session: string | undefined;
  let toolsHealthy = false;
  let error: string | undefined;
  let input = 0, output = 0, cacheRead = 0, cacheWrite = 0, measured = false;
  let sawInit = false;
  /** The outcome is final. From here on only a response pacer is waiting for counts, and every request is denied. */
  let finished = false;
  let spareMs = Number.POSITIVE_INFINITY;
  let childClosed = false;
  const closed = new Promise<void>(resolve => child.once("close", () => { childClosed = true; resolve(); }));
  let models: AssistantModel[] | undefined;
  const pending = new Map<string, { resolve: (v: unknown) => void; reject: (e: unknown) => void }>();

  const write = (frame: Json, opts: { evenIfAborted?: boolean } = {}) => {
    if (!opts.evenIfAborted && hooks.signal?.aborted) throw new Error("The turn was cancelled.");
    if (child.stdin.destroyed || !child.stdin.writable) return;
    child.stdin.write(`${JSON.stringify(frame)}\n`);
  };

  const controlRequest = (subtype: string, extra: Json = {}, opts: { evenIfAborted?: boolean } = {}) =>
    new Promise<unknown>((resolve, reject) => {
      const request_id = randomUUID();
      pending.set(request_id, { resolve, reject });
      write({ type: "control_request", request_id, request: { subtype, ...extra } }, opts);
    });

  const replyCanUse = (request_id: string, response: Json, opts: { evenIfAborted?: boolean } = {}) => {
    write({ type: "control_response", response: { subtype: "success", request_id, response } }, opts);
  };

  const denyTool = (request_id: string, toolName: string, toolUseId: string | undefined, reason: string) => {
    tools.push({ tool: toolName || "tool", status: "denied" });
    replyCanUse(request_id, {
      behavior: "deny",
      message: reason,
      ...(toolUseId ? { toolUseID: toolUseId } : {}),
    });
  };

  const allowTool = (request_id: string, toolName: string, input: unknown, toolUseId: string | undefined) => {
    tools.push({ tool: toolName, status: "allowed" });
    replyCanUse(request_id, {
      behavior: "allow",
      updatedInput: isRecord(input) ? input : {},
      ...(toolUseId ? { toolUseID: toolUseId } : {}),
    });
  };

  const isHookEvent = (event: Json) => {
    const type = typeof event.type === "string" ? event.type : "";
    const subtype = typeof event.subtype === "string" ? event.subtype : "";
    return type === "hook" || type.startsWith("hook_") || subtype.startsWith("hook");
  };

  const onInit = (event: Json) => {
    sawInit = true;
    if (typeof event.session_id === "string") session = event.session_id;
    const listed = Array.isArray(event.tools) ? event.tools.map(String) : null;
    const mcp = Array.isArray(event.mcp_servers) ? event.mcp_servers : null;
    const plugins = Array.isArray(event.plugins) ? event.plugins : null;
    const slash = Array.isArray(event.slash_commands) ? event.slash_commands : null;
    const skills = Array.isArray(event.skills) ? event.skills : null;
    const mode = typeof event.permissionMode === "string" ? event.permissionMode : "";
    const cwd = typeof event.cwd === "string" ? event.cwd : "";
    const version = typeof event.claude_code_version === "string" ? event.claude_code_version : "";
    const pluginsOk = !!plugins && pluginsAllowed(plugins);
    const slashOk = !!slash && slash.length === 0;
    const skillsOk = skills === null || skills.length === 0;
    const matches = mode === plan.permissionMode
      && samePathLoose(cwd, plan.cwd)
      && (!plan.expectVersion || version === plan.expectVersion);
    const wantPacer = plan.tools;
    const wantTools = plan.allowedTools;
    const pacerConnected = !!mcp && mcp.length === 1 && isRecord(mcp[0])
      && mcp[0].name === "pacer" && mcp[0].status === "connected";
    const pacerFailed = !mcp || !mcp.some(s => isRecord(s) && s.name === "pacer" && s.status === "connected");
    const surfaceOk = wantPacer
      ? !!listed && sameToolSet(listed, wantTools) && pacerConnected && pluginsOk && slashOk && skillsOk
      : !!listed && listed.length === 0 && !!mcp && mcp.length === 0 && pluginsOk && slashOk && skillsOk;
    if (surfaceOk && matches) {
      tools.push({ tool: "claude:init", status: wantPacer ? "pacer" : "empty" });
    } else {
      // Init arrived late or wrong: stop allowing tools for the rest of the turn.
      toolsHealthy = false;
      if (listed) for (const name of listed) tools.push({ tool: name, status: "available" });
      if (mcp) for (const server of mcp) {
        if (!isRecord(server)) continue;
        tools.push({
          tool: String(server.name ?? "mcp"),
          status: String(server.status ?? "available"),
        });
      }
      if (plugins) for (const plugin of plugins) {
        const name = isRecord(plugin) ? String(plugin.name ?? "plugin") : "plugin";
        tools.push({ tool: name, status: "available" });
      }
      if (slash) for (const name of slash) tools.push({ tool: String(name), status: "available" });
      if (wantPacer && pacerFailed) error = error ?? "claude pacer MCP server failed to connect";
      else if (!surfaceOk) error = error ?? (wantPacer ? "claude init did not expose exactly the pacer MCP tools" : "claude init surface was not empty");
      else if (!matches) error = error ?? "claude init did not match the issued ask-mode turn";
    }
  };

  const onControlResponse = (msg: Json) => {
    if (msg.type !== "control_response" || !isRecord(msg.response)) return false;
    const response = msg.response;
    const requestId = typeof response.request_id === "string" ? response.request_id : "";
    const wait = requestId ? pending.get(requestId) : undefined;
    if (!wait) return true;
    pending.delete(requestId);
    if (response.subtype === "error") wait.reject(new Error(typeof response.error === "string" ? response.error : "control request failed"));
    else wait.resolve(response.response);
    return true;
  };

  /** A line after the result or a stop: it changes nothing, and whatever it asks for is denied. */
  const onLateLine = (line: string) => {
    let msg: unknown;
    try { msg = JSON.parse(line); } catch { return; }
    if (!isRecord(msg) || onControlResponse(msg)) return;
    if (msg.type !== "control_request" || typeof msg.request_id !== "string") return;
    const toolUseId = isRecord(msg.request) && typeof msg.request.tool_use_id === "string" ? msg.request.tool_use_id : undefined;
    replyCanUse(msg.request_id, { behavior: "deny", message: "this pacer turn has ended", ...(toolUseId ? { toolUseID: toolUseId } : {}) }, { evenIfAborted: true });
  };

  const onLine = (line: string) => {
    if (!line.trim()) return;
    if (finished || hooks.signal?.aborted) { onLateLine(line); return; }
    let msg: Json;
    try {
      const parsed: unknown = JSON.parse(line);
      if (!isRecord(parsed)) throw new Error("not an object");
      msg = parsed;
    } catch {
      error = error ?? "malformed Claude control message";
      finished = true;
      for (const [, w] of pending) w.reject(new Error("malformed Claude control message"));
      pending.clear();
      return;
    }
    if (typeof msg.session_id === "string") session = msg.session_id;

    if (onControlResponse(msg)) return;

    if (msg.type === "control_request" && typeof msg.request_id === "string" && isRecord(msg.request)) {
      const request_id = msg.request_id;
      const req = msg.request;
      const subtype = typeof req.subtype === "string" ? req.subtype : "";
      if (subtype === "can_use_tool") {
        const toolName = typeof req.tool_name === "string" ? req.tool_name : "";
        const toolUseId = typeof req.tool_use_id === "string" ? req.tool_use_id : undefined;
        const input = req.input;
        // Digest-only or unhealthy: deny everything. Otherwise allow only exact host-passed names.
        if (!toolsHealthy || !isAllowedPacerTool(plan.allowedTools, toolName)) {
          denyTool(request_id, toolName, toolUseId, "pacer ask mode allows only the host-issued pacer MCP tools");
          return;
        }
        allowTool(request_id, toolName, input, toolUseId);
        return;
      }
      // Unknown inbound control: fail closed.
      replyCanUse(request_id, { behavior: "deny", message: `unsupported control subtype: ${subtype || "unknown"}` });
      return;
    }

    if (isHookEvent(msg)) {
      error = "a Claude hook lifecycle event ran";
      tools.push({ tool: "claude:hook", status: "present" });
      return;
    }

    if (msg.type === "system" && msg.subtype === "init") {
      onInit(msg);
      return;
    }

    // `--include-partial-messages`: the answer's text as the model writes it. A subagent's text (parent_tool_use_id) is not the answer.
    if (msg.type === "stream_event") {
      const event = isRecord(msg.event) ? msg.event : null;
      const delta = event?.type === "content_block_delta" && isRecord(event.delta) ? event.delta : null;
      if (delta?.type !== "text_delta" || typeof delta.text !== "string" || !delta.text || msg.parent_tool_use_id) return;
      // A delta of text whose whole message was already shown (deltas sent late) is not shown again.
      const id = typeof msg.api_message_id === "string" ? msg.api_message_id : "";
      const sent = (deltaText.get(id) ?? "") + delta.text;
      deltaText.set(id, sent);
      const whole = wholeText.get(id) ?? "";
      if (sent.length <= whole.length && whole.startsWith(sent)) return;
      stream(delta.text);
      return;
    }

    if (msg.type === "assistant") {
      const message = msg.message as { content?: unknown; usage?: Record<string, unknown> } | undefined;
      const content = message?.content;
      if (Array.isArray(content)) {
        for (const block of content) {
          if (!isRecord(block)) continue;
          if (block.type === "text" && typeof block.text === "string") {
            // The whole block is the answer's record; it streams only what its deltas did not already show.
            textParts.push(block.text);
            const id = typeof (message as { id?: unknown } | undefined)?.id === "string" ? (message as { id: string }).id : "";
            wholeText.set(id, (wholeText.get(id) ?? "") + block.text);
            const answer = textParts.join("");
            if (answer.length > streamed.length && answer.startsWith(streamed)) stream(answer.slice(streamed.length));
          } else if (block.type === "tool_use") {
            const name = String(block.name ?? "");
            const idx = tools.findIndex(t => t.tool === name && (t.status === "allowed" || t.status === "denied"));
            if (idx < 0) tools.push({ tool: name, status: "completed" });
            else if (tools[idx]!.status === "allowed") tools[idx] = { tool: name, status: "completed" };
          }
        }
      }
      return;
    }

    if (msg.type === "user") {
      const message = msg.message as { content?: unknown } | undefined;
      if (Array.isArray(message?.content)) {
        for (const block of message!.content as { type?: string; tool_use_id?: string; is_error?: boolean; name?: string }[]) {
          if (block?.type !== "tool_result" || !block.is_error) continue;
          // Mark the most recent matching completed/allowed tool as error.
          for (let i = tools.length - 1; i >= 0; i--) {
            if (tools[i]!.status === "completed" || tools[i]!.status === "allowed") {
              tools[i] = { tool: tools[i]!.tool, status: "error" };
              break;
            }
          }
        }
      }
      return;
    }

    if (msg.type === "result") {
      finished = true;
      if (msg.is_error === true) error = typeof msg.result === "string" ? msg.result : "the agent failed";
      else if (typeof msg.result === "string" && msg.result && !textParts.length) textParts.push(msg.result);
      const usage = msg.usage as Record<string, unknown> | undefined;
      if (usage && typeof usage.input_tokens === "number" && typeof usage.output_tokens === "number") {
        measured = true;
        input = usage.input_tokens;
        output = usage.output_tokens;
        cacheRead = typeof usage.cache_read_input_tokens === "number" ? usage.cache_read_input_tokens : 0;
        cacheWrite = typeof usage.cache_creation_input_tokens === "number" ? usage.cache_creation_input_tokens : 0;
      }
      for (const [, w] of pending) w.reject(new Error("Claude turn ended"));
      pending.clear();
      if (!sawInit && !error) error = "claude stream-json init event was missing";
      spareMs = hooks.onSettled?.(!error && textParts.some(Boolean)) ?? spareMs;
    }
  };

  const rl = createInterface({ input: child.stdout });
  rl.on("line", onLine);
  child.stderr?.resume();
  // A CLI that exits while pacer writes to it ends the turn through its close, not through an unhandled pipe error.
  child.stdin.on("error", () => {});

  const interruptThenKill = () => {
    // Fire interrupt without waiting for a reply; then escalate to signals.
    try {
      write({
        type: "control_request",
        request_id: randomUUID(),
        request: { subtype: "interrupt" },
      }, { evenIfAborted: true });
    } catch { /* ignore */ }
    try { child.kill("SIGTERM"); } catch { /* ignore */ }
    setTimeout(() => { try { child.kill("SIGKILL"); } catch { /* ignore */ } }, 100).unref?.();
    for (const [, w] of pending) w.reject(new Error("The turn was cancelled."));
    pending.clear();
  };
  const onAbort = () => { interruptThenKill(); };
  hooks.signal?.addEventListener("abort", onAbort, { once: true });

  try {
    if (hooks.signal?.aborted) throw new Error("The turn was cancelled.");

    // initialize with empty hooks (host answers can_use_tool; settings already disableAllHooks).
    const initialized = await controlRequest("initialize", { hooks: {} });
    // `value` is what `--model` takes; `default` is the CLI's own unset state, not a choice.
    const listed = cleanModels(isRecord(initialized) ? initialized.models : undefined, m => [m.value === "default" ? null : m.value, m.displayName]);
    if (listed.length) models = listed;

    // Real Claude (2.1.x) emits stream-json `system`/`init` only after the first user message,
    // not after `initialize`. Do not fail closed here — wait until the turn ends (below).
    // MCP health via control protocol (Orca polls mcpServerStatus → subtype mcp_status).
    // Claude often reports the pacer server as `pending` for a short window after initialize;
    // poll until connected (with tools) or the budget expires before choosing digest-only.
    if (plan.tools && !error?.includes("hook")) {
      const mcpWaitMs = 15_000;
      const mcpStarted = Date.now();
      let lastStatus: unknown;
      try {
        while (Date.now() - mcpStarted < mcpWaitMs) {
          if (hooks.signal?.aborted) throw new Error("The turn was cancelled.");
          lastStatus = await controlRequest("mcp_status");
          if (mcpStatusHealthy(lastStatus, plan.allowedTools)) {
            toolsHealthy = true;
            break;
          }
          const servers = Array.isArray((lastStatus as { mcpServers?: unknown })?.mcpServers)
            ? (lastStatus as { mcpServers: { status?: string }[] }).mcpServers
            : [];
          const pending = servers.some(s => s.status === "pending" || s.status === "connecting");
          if (!pending && servers.length > 0) break;
          await new Promise<void>(r => {
            const t = setTimeout(r, 200);
            t.unref?.();
          });
        }
        if (!toolsHealthy && lastStatus !== undefined) {
          toolsHealthy = mcpStatusHealthy(lastStatus, plan.allowedTools);
        }
      } catch (e) {
        if (e instanceof Error && e.message === "The turn was cancelled.") throw e;
        toolsHealthy = false;
      }
      if (!toolsHealthy) {
        // Init may already have recorded a connect failure; prefer digest-only for this turn.
        if (!error || /pacer MCP server failed to connect/i.test(error)) {
          error = "pacer MCP tools were not confirmed via mcp_status; answering from the digest only";
        }
        // Keep any init record; health false drives deny-all + unavailable note.
      }
    } else if (!plan.tools) {
      toolsHealthy = false;
    }

    // A hard init/hook failure still ends the turn without prompting when hooks fired.
    if (tools.some(t => t.tool === "claude:hook")) {
      return {
        text: textParts.join(""),
        ...(session ? { session } : {}),
        usage: {
          input, output,
          ...(cacheRead ? { cacheRead } : {}),
          ...(cacheWrite ? { cacheWrite } : {}),
          coverage: measured ? "measured" : "unknown",
        },
        tools: tools.slice(0, 64),
        toolsHealthy: false,
        error: error ?? "a Claude hook lifecycle event ran",
        deltas,
      };
    }

    const promptText = plan.tools && !toolsHealthy
      ? `${TOOLS_UNAVAILABLE_NOTE}\n\n${plan.prompt}`
      : plan.prompt;

    write({
      type: "user",
      message: {
        role: "user",
        content: [{ type: "text", text: promptText }],
      },
    });

    // Wait until result, cancel, or child close.
    await new Promise<void>((resolve) => {
      if (finished || hooks.signal?.aborted) { resolve(); return; }
      const tick = setInterval(() => {
        if (finished || childClosed || hooks.signal?.aborted) { clearInterval(tick); resolve(); }
      }, 10);
      tick.unref?.();
    });

    if (!sawInit && !error) error = "claude stream-json init event was missing";

    // The answer has streamed already and the outcome is frozen. Ask for the figure on the still-open session, briefly
    // and only with time to spare; a refusal, a silence or nonsense never fails the turn.
    const askMs = Math.min(hooks.contextTimeoutMs ?? CONTEXT_REQUEST_MS, spareMs);
    if (hooks.onContext && finished && !error && askMs > 0 && !childClosed && !hooks.signal?.aborted) {
      let timer: ReturnType<typeof setTimeout> | undefined;
      try {
        const raw = await Promise.race([
          controlRequest("get_context_usage"),
          new Promise<never>((_, reject) => {
            timer = setTimeout(() => reject(new Error("context request timed out")), askMs);
            void closed.then(() => reject(new Error("closed")));
          }),
        ]);
        const figure = isRecord(raw) ? contextFigure(raw.totalTokens, raw.maxTokens) : null;
        if (figure) hooks.onContext(figure.used, figure.max);
      } catch { pending.clear(); } finally { clearTimeout(timer); }
    }

    return {
      text: textParts.join(""),
      ...(session ? { session } : {}),
      usage: {
        input, output,
        ...(cacheRead ? { cacheRead } : {}),
        ...(cacheWrite ? { cacheWrite } : {}),
        coverage: measured ? "measured" : "unknown",
      },
      tools: tools.slice(0, 64),
      toolsHealthy,
      ...(error ? { error } : {}),
      deltas,
      ...(models ? { models } : {}),
    };
  } catch (e) {
    const message = e instanceof Error ? e.message : String(e);
    return {
      text: textParts.join(""),
      ...(session ? { session } : {}),
      usage: {
        input, output,
        ...(cacheRead ? { cacheRead } : {}),
        ...(cacheWrite ? { cacheWrite } : {}),
        coverage: measured ? "measured" : "unknown",
      },
      tools: tools.slice(0, 64),
      toolsHealthy,
      error: message,
      deltas,
    };
  } finally {
    hooks.signal?.removeEventListener("abort", onAbort);
    rl.close();
    try { child.stdin.end(); } catch { /* ignore */ }
  }
}

/** Claude control-protocol harness: resumes sessions, reports its own context figure after the answer and the model list from `initialize` (recorded with Claude Code 2.1.332). */
export const harness: AssistantHarness<ClaudeControlPlan> = {
  id: "claude",
  capabilities: ({ liveToolsProved }) => ({ liveTools: liveToolsProved, resume: true, contextUsage: true, models: "reported" }),
  parsePlan: parseClaudeControlPlan,
  run: async (plan, child, events, signal) => harnessResult(await runClaudeControlTurn(child, plan, { signal, onDelta: events.text, onContext: events.context, onSettled: events.settled })),
};
