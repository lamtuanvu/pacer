// Plugin tools and commands for agents and people (plugin protocol 1.13.0, ADR 0016 section 3). Additive and v3-only.
//
// The service derives who is calling from the transport; no request field says it:
// - a valid work grant is an executor, of the grant's own task. An executor session without one is refused, never
//   treated as someone else;
// - the app's session, or the local person's (`X-Pacer-Session`), is the user;
// - any other authenticated local caller is a planner, the least trusted of the rest.
// Run grants (orchestrators), assistant grants and enforcement tokens are refused, as are paired machines: no peer
// credential reaches an operation (SEC-13). As caller-policy.ts notes, a same-user agent that reads the operator
// token is not stopped by any of this.
import { z } from "zod";
import { OP_SCHEMAS } from "@pacer/protocol-schema/client/ops";
import { isAbsolute } from "node:path";
import { CoreError } from "../core/errors";
import { authorizeWorkGrant } from "../dispatch/work";
import { isExecutorSession, isOrchestratorSession } from "../install/role";
import { publishConfigChange } from "../core/events";
import { callerParticipant } from "../messaging/participants";
import { neverEnabled, OFF_BY_DEFAULT_HINT } from "../core/plugins";
import { pluginRegistry } from "../plugins";
import { callPluginTool, listedPluginTools, runPluginCommand } from "../plugins/tool-call";
import { setPlannerTools } from "../plugins/tool-consent";
import { assertLocalTask } from "../plugins/tree-grant";
import type { PluginCaller } from "../plugins/tools-protocol";
import { readTask } from "../tasks/store";
import type { Ctx } from "../types";
import type { OpDef, OpDeps } from "./ops";

const op = <P extends z.ZodTypeAny>(def: OpDef<P>) => def as unknown as OpDef;
const refuse = (message: string, hint?: string): never => { throw new CoreError("not_allowed", message, hint); };

export function pluginCallerOf(ctx: Ctx, deps: OpDeps): PluginCaller {
  if (!deps.inService) return refuse("This operation requires a running service", "Start pacer serve, or open the pacer app.");
  const { env } = ctx;
  if (env.PACER_RUN_GRANT || isOrchestratorSession(ctx)) return refuse("Orchestrator turns cannot call plugin tools or commands");
  if (env.PACER_ASSISTANT_GRANT || env.PACER_ENFORCEMENT_TOKEN) return refuse("This credential cannot call plugin tools or commands");
  if (env.PACER_WORK_GRANT) return executorCaller(ctx, env.PACER_WORK_GRANT);
  if (isExecutorSession(ctx)) return refuse("An executor calls plugin tools and commands with its work grant");
  return { kind: callerParticipant(ctx, deps).id === "human" ? "user" : "planner" };
}

function executorCaller(ctx: Ctx, grant: string): PluginCaller {
  const { taskId } = authorizeWorkGrant(ctx, grant);
  const task = readTask(ctx, taskId);
  // First, so a task on another machine lists nothing and is refused before its input or the plugin is looked at.
  if (task) assertLocalTask(task);
  const workdir = task?.worktree ?? task?.run?.workdir;
  if (!workdir || !isAbsolute(workdir)) return refuse("This task has no local folder to call plugin tools from");
  const repo = task?.brief.repo;
  return { kind: "executor", taskId, workdir, ...(repo && isAbsolute(repo) ? { repo } : {}) };
}

export const pluginToolOps: Record<string, OpDef> = {
  "plugin.tool.list": op({ ...OP_SCHEMAS["plugin.tool.list"],
    handler: (ctx, _p, deps) => {
      const caller = pluginCallerOf(ctx, deps).kind;
      return { caller, tools: listedPluginTools(ctx, caller) };
    },
  }),
  "plugin.tool.call": op({ ...OP_SCHEMAS["plugin.tool.call"],
    handler: async (ctx, p, deps) => {
      const caller = pluginCallerOf(ctx, deps);
      return { plugin: p.plugin, ...await callPluginTool(ctx, p.plugin, p.tool, p.input, caller, { signal: ctx.operation?.signal }) };
    },
  }),
  "plugin.command.run": op({ ...OP_SCHEMAS["plugin.command.run"],
    handler: (ctx, p, deps) => {
      const caller = pluginCallerOf(ctx, deps);
      return runPluginCommand(ctx, p.plugin, p.command, p.argv, p.stdin, caller, { signal: ctx.operation?.signal });
    },
  }),
  "plugin.tool.allow": op({ ...OP_SCHEMAS["plugin.tool.allow"],
    handler: async (ctx, p, deps) => {
      if (isExecutorSession(ctx) || callerParticipant(ctx, deps).id !== "human")
        refuse(`Only the person may change which plugin tools and commands planner sessions use, in their own terminal: pacer plugin tools ${p.plugin} ${p.allow ? "on" : "off"}`);
      if (p.allow) {
        const plugin = pluginRegistry(ctx).list(ctx).find(candidate => candidate.id === p.plugin);
        if (!plugin) throw new CoreError("unknown_plugin", `unknown plugin ${p.plugin}`);
        if (!plugin.contributes.includes("mcpTools") && !plugin.contributes.includes("commands")) throw new CoreError("invalid_input", `plugin ${p.plugin} has no tools or commands`);
        if ((!plugin.bundled && !plugin.grant) || neverEnabled(plugin)) throw new CoreError("plugin_unavailable", `plugin ${p.plugin} is not enabled`, pluginRegistry(ctx).offByDefault(p.plugin) ? OFF_BY_DEFAULT_HINT : `Enable it first: pacer plugin enable ${p.plugin}`);
      }
      await setPlannerTools(ctx, p.plugin, p.allow);
      await publishConfigChange(ctx, "plugins");
      return { plugin: p.plugin, allowed: p.allow };
    },
  }),
};
