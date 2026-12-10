import { connectClient } from "../api/client";
import { HttpClient } from "../api/http-client";
import {callOp} from "../api/ops";
import { previewInputSchema } from "../dispatch/types";
import { randomUUID } from "node:crypto";
import { isAbsolute } from "node:path";
import { resolveRepoInput } from "../core/repos";
import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { CallToolRequestSchema, ListToolsRequestSchema } from "@modelcontextprotocol/sdk/types.js";
import { z } from "zod";
import pkg from "../../package.json";
import { KINDS } from "../config/strategy";
import * as core from "../core";
import { CoreError } from "../core/errors";
import { toolDefinitions } from "../assistant/tools";
import { inProcessExecutor, isExecutorSession } from "../install/role";
import { assertCallerCanInvoke } from "../api/caller-policy";
import { callerParticipant } from "../messaging/participants";
import { DEFAULT_PORT } from "../serve/constants";
import { registerCanvasTools } from "./canvas-tools";
import { addPluginTools } from "./plugin-tools";
import { callerReach } from "../messaging/caller-reach";
import { MSG_KINDS } from "../messaging/types";
import { makeCtx } from "../ctx";
import { type SpawnRunner, EXECUTOR_DELEGATE_ERROR, delegateSchema, parseDelegateBrief, summarizeTask, spawnRunner, difficultyWarning } from "../tasks/api";
import { appendLabel } from "../tasks/labels";
import type { Ctx } from "../types";
import { RUN_GRANT_OPS } from "../workflow/run-grant";
import { verifiedStepWorker } from "../workflow/step-identity";

import * as strategies from "../strategy/service";

const json = (value: Record<string, unknown>) => ({
  content: [{ type: "text" as const, text: JSON.stringify(value, null, 1) }],
  structuredContent: value,
});

export { summarizeTask } from "../tasks/api";

/**
 * `pacer mcp --assistant`: the assistant's own tool set, forwarded to the client op `assistant.tool`.
 * It reads the service address, the grant and the turn from the environment only — never a token
 * file, so it works with `PACER_HOME` pointing at an empty directory. Without a live grant it
 * registers nothing usable and every call errors (spec §2, validation).
 */
interface AssistantLink { base: string; grant: string; turnId: string }
function assistantLink(getCtx: () => Ctx): AssistantLink | null {
  const env = getCtx().env;
  const grant = env.PACER_ASSISTANT_GRANT ?? "";
  const turnId = env.PACER_ASSISTANT_TURN ?? "";
  // No default address: the host that issued the grant names its service, or nothing is usable.
  const base = env.PACER_ASSISTANT_URL ?? "";
  if (!/^pag_[0-9a-f]{64}$/.test(grant)) return null;
  if (!/^[A-Za-z0-9_-]{1,128}$/.test(turnId)) return null;
  if (!/^http:\/\/127\.0\.0\.1:[0-9]+\/?$/.test(base)) return null;
  return { base, grant, turnId };
}

function assistantMcpServer(getCtx: () => Ctx): McpServer {
  const server = new McpServer({ name: "pacer", version: pkg.version });
  const tools = toolDefinitions();
  const link = assistantLink(getCtx);
  server.server.registerCapabilities({ tools: { listChanged: false } });
  server.server.setRequestHandler(ListToolsRequestSchema, () => ({
    tools: (link ? tools.map(tool => ({ name: tool.name, description: tool.description, inputSchema: tool.parameters })) : []) as never,
  }));
  server.server.setRequestHandler(CallToolRequestSchema, async request => {
    const refuse = (error: string) => ({ ...json({ error }), isError: true });
    if (!link) return refuse("This assistant MCP server has no live grant.");
    const name = request.params.name;
    if (!tools.some(tool => tool.name === name)) return refuse(`Unknown tool ${name}.`);
    try {
      const client = new HttpClient(link.base, link.grant, { protocol: 3 });
      try {
        return json(await client.call<Record<string, unknown>>("assistant.tool",
          { turnId: link.turnId, name, params: request.params.arguments ?? {} }));
      } finally { client.close(); }
    } catch (error) {
      return refuse(error instanceof Error ? error.message : "assistant.tool failed");
    }
  });
  return server;
}

/**
 * A workflow step worker's reports, run in this process like `pacer step result`: the identity is the
 * attempt credential in this environment, which gains no HTTP operation. `authorizeWorkOperation`
 * answers every call again, so a settled or revoked attempt is refused.
 */
function registerStepTools(server: McpServer, getCtx: () => Ctx): void {
  const report = async (op: string, params: Record<string, unknown>) => {
    try { return json(await callOp(getCtx(), op, params) as Record<string, unknown>); }
    catch (error) { return { ...json({ error: error instanceof Error ? error.message : "Step report failed" }), isError: true }; }
  };
  server.registerTool("step_result", { description: "Record your workflow step's structured result.", inputSchema: { result: z.record(z.string(), z.unknown()) } },
    async (p) => report("step.result", p));
  server.registerTool("step_artifact", { description: "Attach a file from your step's worktree or evidence directory to the run.", inputSchema: { path: z.string(), label: z.string() } },
    async (p) => report("step.artifact", p));
  if (!getCtx().env.PACER_WORK_GRANT) return; // The unscoped server already has pacer_question.
  server.registerTool("pacer_question", {
    description: "Ask a structured question about your own workflow step, then stop and wait for the answer.",
    inputSchema: {
      action: z.enum(["ask"]),
      text: z.string(),
      answerType: z.enum(["single", "multi", "text", "yes_no", "approve_revise"]),
      options: z.array(z.object({ value: z.string(), note: z.string().optional() })).optional(),
      recommended: z.string().optional(),
      blocks: z.enum(["step", "branch", "nothing"]).optional(),
      artifact: z.string().optional(),
    },
  }, async ({ action: _, blocks, ...p }) => report("question.ask", { ...p, blocks: blocks ?? "step" }));
}

export function createMcpServer(getCtx: () => Ctx, opts: { spawnRunner?: SpawnRunner; assistant?: boolean } = {}): McpServer {
  if (opts.assistant) return assistantMcpServer(getCtx);
  const server = new McpServer({ name: "pacer", version: pkg.version });
  // Each MCP server (one per connected planner) is its own client instance for the task_send driving lease.
  const instance = { label: "mcp/stdio", id: `${process.pid}-${randomUUID().slice(0, 8)}` };
  // Orchestrator without a grant: fail closed — no planner tool surface (M1).
  if (getCtx().env.PACER_ROLE === "orchestrator" && !getCtx().env.PACER_RUN_GRANT) {
    server.registerTool("run_grant_required", {
      description: "PACER_ROLE=orchestrator requires a live PACER_RUN_GRANT; no other tools are available.",
      inputSchema: {},
    }, async () => ({ ...json({ error: "PACER_ROLE=orchestrator requires a live PACER_RUN_GRANT" }), isError: true }));
    return server;
  }
  // Orchestrator run grant: only RUN_GRANT_OPS, forwarded over HTTP with the prg_ bearer.
  if (getCtx().env.PACER_RUN_GRANT) {
    const scoped = async (op: string, params: Record<string, unknown>) => {
      if (!(RUN_GRANT_OPS as readonly string[]).includes(op)) {
        return { ...json({ error: "Operation is not allowed by this run grant" }), isError: true };
      }
      try {
        const client = await connectClient(getCtx(), { protocol: 3, allowFallback: false });
        try { return json(await client.call<Record<string, unknown>>(op, params)); }
        finally { client.close(); }
      } catch (error) { return { ...json({ error: error instanceof Error ? error.message : "Scoped request failed" }), isError: true }; }
    };
    server.registerTool("task_review", { description: "Review a step task in this run: accept, reject, or send_back (continues the same task; needs a note). Never retry.", inputSchema: { task_id: z.string(), verdict: z.enum(["accept", "reject", "send_back"]), expect_rev: z.number().int().positive(), note: z.string().optional() } },
      async ({ task_id, verdict, expect_rev, note }) => scoped("task.review", { id: task_id, verdict, expect_rev, note }));
    server.registerTool("task_stop", { description: "Stop a step task in this run.", inputSchema: { task_id: z.string(), expect_rev: z.number().int().positive().optional() } },
      async ({ task_id, expect_rev }) => scoped("task.stop", { id: task_id, expect_rev }));
    server.registerTool("step_result", { description: "Record this orchestrator step's structured result.", inputSchema: { result: z.record(z.string(), z.unknown()) } },
      async ({ result }) => scoped("step.result", { result }));
    server.registerTool("step_artifact", { description: "Attach a file from this step's worktree or evidence directory to the run.", inputSchema: { path: z.string(), label: z.string() } },
      async (p) => scoped("step.artifact", p));
    server.registerTool("run_get", { description: "Read this run (rev, steps) so sync/publish can pass expect_rev.", inputSchema: { id: z.string() } },
      async (p) => scoped("run.get", p));
    server.registerTool("run_sync_base", { description: "Merge the base branch tip into this run's branch.", inputSchema: { id: z.string(), expect_rev: z.number().int().positive() } },
      async (p) => scoped("run.sync_base", p));
    server.registerTool("run_publish", { description: "Push the run branch and open a PR when the publishing gate allows it.", inputSchema: { id: z.string(), draft: z.boolean(), title: z.string(), body: z.string(), expect_rev: z.number().int().positive() } },
      async (p) => scoped("run.publish", p));
    server.registerTool("run_decide", { description: "Answer an auto human step under this run grant.", inputSchema: { id: z.string(), step: z.string(), choice: z.string(), reason: z.string() } },
      async (p) => scoped("run.decide", p));
    server.registerTool("run_choose", { description: "Choose a child workflow for a choose_workflow step.", inputSchema: { id: z.string(), step: z.string(), workflow: z.string(), reason: z.string() } },
      async (p) => scoped("run.choose", p));
    server.registerTool("run_submit_graph", {
      description: "Submit a generated sub-workflow for a waiting generate step under this run grant.",
      inputSchema: {
        id: z.string(),
        step: z.string(),
        source: z.union([z.string().min(1), z.record(z.string(), z.unknown())]),
      },
    }, async (p) => scoped("run.submit_graph", p));
    server.registerTool("step_skip", {
      description: "Skip a failed step under this run grant. Held (review-rejected) fan-out branches go through the join as skipped; ordinary failed fan-out branches are only dismissed (wake clears, branch stays failed). Pass branch when several fan-out failures are open.",
      inputSchema: { id: z.string(), step: z.string(), branch: z.string().min(1).max(128).optional() },
    }, async (p) => scoped("step.skip", p));
    server.registerTool("step_retry", {
      description: "Retry a failed step under this run grant, including a failed fan-out branch while its join waits (branch-only). Pass branch when several fan-out failures are open.",
      inputSchema: { id: z.string(), step: z.string(), branch: z.string().min(1).max(128).optional() },
    }, async (p) => scoped("step.retry", p));
    server.registerTool("pacer_question", {
      description: "Ask, answer, escalate, get or list structured run questions in this grant's run tree.",
      inputSchema: {
        action: z.enum(["ask", "answer", "escalate", "get", "list"]),
        text: z.string().optional(),
        answerType: z.enum(["single", "multi", "text", "yes_no", "approve_revise"]).optional(),
        options: z.array(z.object({ value: z.string(), note: z.string().optional() })).optional(),
        recommended: z.string().optional(),
        blocks: z.enum(["step", "branch", "nothing"]).optional(),
        artifact: z.string().optional(),
        id: z.string().optional(),
        answer: z.string().optional(),
        note: z.string().optional(),
        suggested: z.string().optional(),
        reason: z.string().optional(),
        expect_rev: z.number().int().positive().optional(),
        stepId: z.string().optional(),
        attempt: z.number().int().positive().optional(),
        runId: z.string().optional(),
        run: z.string().optional(),
        status: z.enum(["open", "answered", "withdrawn"]).optional(),
      },
    }, async (p) => {
      if (p.action === "ask") {
        return scoped("question.ask", {
          text: p.text, answerType: p.answerType, options: p.options, recommended: p.recommended,
          blocks: p.blocks ?? "step", stepId: p.stepId, attempt: p.attempt, runId: p.runId,
          artifact: p.artifact,
        });
      }
      if (p.action === "answer") {
        return scoped("question.answer", { id: p.id, answer: p.answer, note: p.note, expect_rev: p.expect_rev });
      }
      if (p.action === "escalate") {
        return scoped("question.escalate", { id: p.id, suggested: p.suggested, reason: p.reason, expect_rev: p.expect_rev });
      }
      if (p.action === "get") return scoped("question.get", { id: p.id });
      return scoped("question.list", { run: p.run, status: p.status });
    });
    return server;
  }
  if (getCtx().env.PACER_WORK_GRANT) {
    const scoped = async (op: string, params: Record<string, unknown>) => {
      try {
        const client = await connectClient(getCtx(), {protocol: 3});
        try { return json(await client.call<Record<string, unknown>>(op, params)); }
        finally { client.close(); }
      } catch (error) { return {...json({error:error instanceof Error?error.message:"Scoped request failed"}),isError:true}; }
    };
    server.registerTool("delegate", {description:"Delegate a scoped child. requestId makes retries safe.",inputSchema:{goal:z.string().min(1),requestId:z.string().min(1),difficulty:delegateSchema.difficulty,model:delegateSchema.model,title:z.string().optional(),kind:z.string().optional(),acceptance:z.string().optional(),acceptance_timeout_min:delegateSchema.acceptance_timeout_min,context:z.string().optional(),constraints:z.string().optional(),executor:z.string().optional()}}, async input=>scoped("dispatch.child",input));
    server.registerTool("task_status", {description:"Read a task in your own work subtree.",inputSchema:{task_id:z.string()}},async({task_id})=>scoped("task.get",{id:task_id}));
    server.registerTool("task_wait", {description:"Wait for a task in your own work subtree.",inputSchema:{task_id:z.string(),timeout_s:z.number().int().min(1).max(3000).optional()}},async({task_id,timeout_s})=>scoped("dispatch.wait",{id:task_id,timeout_s}));
    server.registerTool("task_review", {description:"Review a child task at the revision shown by work_tree; you cannot review yourself.",inputSchema:{task_id:z.string(),accepted:z.boolean(),expect_rev:z.number().int().positive(),note:z.string().optional()}},async({task_id,accepted,note,expect_rev})=>scoped("dispatch.review",{id:task_id,accepted,note,expect_rev}));
    server.registerTool("work_retry", {description:"Retry a settled child in the same work item. Use a stable requestId; you cannot retry yourself.",inputSchema:{task_id:z.string(),expect_rev:z.number().int().positive(),requestId:z.string().min(1),feedback:z.string().max(2000).optional()}},async({task_id,...input})=>scoped("dispatch.retry",{id:task_id,...input}));
    server.registerTool("work_answer", {description:"Answer a question from a child in the same work item. Use a stable requestId.",inputSchema:{task_id:z.string(),expect_rev:z.number().int().positive(),requestId:z.string().min(1),text:z.string().min(1).max(2000)}},async({task_id,...input})=>scoped("dispatch.answer",{id:task_id,...input}));
    server.registerTool("work_tree", {description:"Read your own work subtree and decisions.",inputSchema:{task_id:z.string()}},async({task_id})=>scoped("dispatch.tree",{id:task_id}));
    server.registerTool("work_events", {description:"Read your own work events after a cursor.",inputSchema:{task_id:z.string(),after:z.number().int().nonnegative().optional()}},async({task_id,after})=>scoped("dispatch.events",{id:task_id,after}));
    server.registerTool("task_stop", {description:"Stop a task in your own work subtree.",inputSchema:{task_id:z.string(),expect_rev:z.number().int().positive().optional()}},async({task_id,expect_rev})=>scoped("dispatch.stop",{id:task_id,expect_rev}));
    server.registerTool("msg_send",{description:"Send a message to your parent, a sibling or your child task. A finished task resumes with it.",inputSchema:{to:z.string(),body:z.string().min(1),kind:z.enum(["message","question","answer","report"]).optional(),reply_to:z.string().optional(),request_id:z.string().optional()}},async(p)=>scoped("msg.send",p));
    server.registerTool("msg_inbox",{description:"Unread messages for you.",inputSchema:{}},async()=>scoped("msg.inbox",{}));
    server.registerTool("msg_wait",{description:"Wait for a message or a reply.",inputSchema:{reply_to:z.string().optional(),timeout_s:z.number().int().min(1).max(3000).optional()}},async(p)=>scoped("msg.wait",p));
    server.registerTool("msg_log",{description:"A task's message thread.",inputSchema:{task:z.string()}},async(p)=>scoped("msg.log",p));
    server.registerTool("msg_read",{description:"Mark your messages read so msg_wait blocks for new ones.",inputSchema:{ids:z.array(z.string()).min(1)}},async(p)=>scoped("msg.read",p));
    server.registerTool("msg_close",{description:"Close a task in your subtree for further messages. Records no review verdict.",inputSchema:{task:z.string()}},async(p)=>scoped("msg.close",p));
    server.registerTool("tree_status",{description:"Turn state of a task tree.",inputSchema:{task:z.string()}},async(p)=>scoped("tree.status",p));
    // Design canvas, scoped by the grant to the executor's own worktree. A wait outlives the client's default timeout,
    // and a cancelled call closes its connection so the service stops waiting.
    registerCanvasTools(server,async(op,params,signal,timeoutS)=>{
      const env=getCtx().env;
      const client=new HttpClient(`http://127.0.0.1:${env.PACER_PORT??DEFAULT_PORT}`,env.PACER_WORK_GRANT!,{protocol:3,...(timeoutS!==undefined?{timeoutMs:(timeoutS+30)*1000}:{})});
      const stop=()=>client.close();
      if(signal?.aborted)stop();else signal?.addEventListener("abort",stop,{once:true});
      try{return await client.call(op,params);}
      finally{signal?.removeEventListener("abort",stop);client.close();}
    });
    // A work grant calls question.* only as a step worker asking about its own step; no dead branch (M-i).
    if (verifiedStepWorker(getCtx())) registerStepTools(server, getCtx);
    addPluginTools(server, getCtx);
    return server;
  }
  const spawnFn = opts.spawnRunner ?? spawnRunner;
  // A strict step attempt without delegation holds only its enforcement token.
  if (verifiedStepWorker(getCtx())) registerStepTools(server, getCtx);

  server.registerTool("budget_status", {
    description: "Budget status for every subscription: usage vs pace, verdicts, the planner's mode and the ranked executors. Call at session start and before large delegation decisions.",
    inputSchema: {},
  }, async () => {
    const ctx = getCtx();
    return json({ ...(await core.routing.status(ctx)) });
  });

  server.registerTool("dispatch_preview", {
    description: "Preview model/account selection with reasons and uncertainty. Uses cached observations; launches nothing and changes no strategy.",
    inputSchema: previewInputSchema.shape,
  }, async input => {
    try {
      const ctx = getCtx();
      const client = await connectClient(ctx, {protocol: 3});
      try {
        const result = client.kind === "inprocess" ? await core.dispatch.previewDispatch(ctx, input) : await client.call<Record<string, unknown>>("dispatch.preview", input);
        return json({ ...result });
      } finally { client.close(); }
    }
    catch (error) { return { ...json({ error: error instanceof Error ? error.message : "Preview failed" }), isError: true }; }
  });
  server.registerTool("work_retry", {description:"Retry settled managed work in the same task and worktree with revision protection.",inputSchema:{task_id:z.string(),expect_rev:z.number().int().positive(),requestId:z.string().min(1),feedback:z.string().max(2000).optional()}},async({task_id,...input})=>json(await callOp(getCtx(),"dispatch.retry",{id:task_id,...input},{spawnRunner:spawnFn}) as Record<string,unknown>));
  server.registerTool("work_answer", {description:"Answer a managed work question and resume the same task.",inputSchema:{task_id:z.string(),expect_rev:z.number().int().positive(),requestId:z.string().min(1),text:z.string().min(1).max(2000)}},async({task_id,...input})=>json(await callOp(getCtx(),"dispatch.answer",{id:task_id,...input},{spawnRunner:spawnFn}) as Record<string,unknown>));

  server.registerTool("route", {
    description: "Which executors pacer would use for a task kind, in order, with reasons and exclusions. Runs nothing.",
    inputSchema: { kind: z.enum(KINDS).optional() },
  }, async ({ kind }) => {
    const ctx = getCtx();
    return json(await core.routing.route(ctx, kind ?? null));
  });

  server.registerTool("delegate", {
    description: "Hand an execution task to an executor (chosen by budget and priority unless `executor` is given). Returns a task_id immediately; poll with task_status or block with task_wait. Review the diff yourself before reporting done, then call task_review.",
    inputSchema: delegateSchema,
  }, async (a) => {
    const ctx = getCtx();
    if (isExecutorSession(ctx)) throw new Error(EXECUTOR_DELEGATE_ERROR);
    const input = parseDelegateBrief(a, process.cwd());
    const repoRef=await resolveRepoInput(ctx,input.brief.repo);
    const origin = callerParticipant(ctx, msgDeps()).id;
    // The MCP server is a child of the planner and inherits its environment.
    const reach = callerReach(ctx, origin);
    const t = await core.tasks.delegate(ctx, {...input, brief:{...input.brief,repo:isAbsolute(input.brief.repo)?input.brief.repo:repoRef.path}, source:"planner", repoRef, origin, ...(reach?{callerReach:reach}:{})}, spawnFn);
    return json({...summarizeTask(t), ...(t.difficultySource === "unspecified" ? {warnings: [difficultyWarning()]} : {})});
  });

  server.registerTool("task_status", {
    description: "Current state and result of a delegated task.",
    inputSchema: { task_id: z.string() },
  }, async ({ task_id }) => json(summarizeTask(core.tasks.get(getCtx(), task_id))));

  server.registerTool("task_wait", {
    description: "Block until a delegated task finishes or timeout_s passes (default 600, max 3000), then return its state.",
    inputSchema: { task_id: z.string(), timeout_s: z.number().int().min(1).max(3000).optional() },
  }, async ({ task_id, timeout_s }) => json(summarizeTask(await core.tasks.wait(getCtx(), task_id, timeout_s ?? 600))));

  server.registerTool("task_send", {
    description: "Send one message into a running interactive lane's live agent (delegate --interactive); a lane waiting on its question is answered with task_answer instead. Refused when the agent is not in its terminal's foreground, or while another client drove the lane in the last 60 seconds unless force.",
    inputSchema: {task_id:z.string(), text:z.string().min(1).max(4000), force:z.boolean().optional(), expect_rev:z.number().int().positive().optional()},
  }, async ({task_id,text,force,expect_rev}) => json(await callOp(getCtx(),"task.send",{id:task_id,text,force,expect_rev},{client:"mcp/stdio",clientInstance:instance}) as Record<string,unknown>));
  // CLI and MCP from the same planner share one inbox: callerParticipant resolves the planner session from
  // its environment first, so "external:mcp" applies only when no planner environment is present.
  const msgDeps = () => ({ spawnRunner: spawnFn, participant: "external:mcp" });
  server.registerTool("task_answer", {
    description: "Answer an executor question. A local task with a resumable session continues in that session once project policy admits it; otherwise the task is retried on the same executor. Only needs_input tasks can be answered.",
    inputSchema: {task_id:z.string(), text:z.string().min(1).max(2000), expect_rev:z.number().int().positive().optional()},
  }, async ({task_id,text,expect_rev}) => json(await callOp(getCtx(),"task.answer",{id:task_id,text,expect_rev},msgDeps()) as Record<string,unknown>));
  server.registerTool("pacer_question", {
    description: "Ask, answer, escalate, get, list or convert structured run questions (person and executor surfaces).",
    inputSchema: {
      action: z.enum(["ask", "answer", "escalate", "get", "list", "convert"]),
      text: z.string().optional(),
      answerType: z.enum(["single", "multi", "text", "yes_no", "approve_revise"]).optional(),
      options: z.array(z.object({ value: z.string(), note: z.string().optional() })).optional(),
      recommended: z.string().optional(),
      blocks: z.enum(["step", "branch", "nothing"]).optional(),
      artifact: z.string().optional(),
      id: z.string().optional(),
      answer: z.string().optional(),
      note: z.string().optional(),
      suggested: z.string().optional(),
      reason: z.string().optional(),
      expect_rev: z.number().int().positive().optional(),
      stepId: z.string().optional(),
      attempt: z.number().int().positive().optional(),
      runId: z.string().optional(),
      run: z.string().optional(),
      status: z.enum(["open", "answered", "withdrawn"]).optional(),
    },
  }, async (p) => {
    if (p.action === "ask") {
      return json(await callOp(getCtx(), "question.ask", {
        text: p.text, answerType: p.answerType, options: p.options, recommended: p.recommended,
        blocks: p.blocks ?? "step", stepId: p.stepId, attempt: p.attempt, runId: p.runId,
        artifact: p.artifact,
      }, msgDeps()) as Record<string, unknown>);
    }
    if (p.action === "answer") {
      return json(await callOp(getCtx(), "question.answer", {
        id: p.id, answer: p.answer, note: p.note, expect_rev: p.expect_rev,
      }, msgDeps()) as Record<string, unknown>);
    }
    if (p.action === "escalate") {
      return json(await callOp(getCtx(), "question.escalate", {
        id: p.id, suggested: p.suggested, reason: p.reason, expect_rev: p.expect_rev,
      }, msgDeps()) as Record<string, unknown>);
    }
    if (p.action === "get") return json(await callOp(getCtx(), "question.get", { id: p.id }, msgDeps()) as Record<string, unknown>);
    if (p.action === "convert") {
      return json(await callOp(getCtx(), "question.convert_prompt", { id: p.id }, msgDeps()) as Record<string, unknown>);
    }
    return json(await callOp(getCtx(), "question.list", { run: p.run, status: p.status }, msgDeps()) as Record<string, unknown>);
  });
  server.registerTool("msg_send", {
    description: "Send a message to an agent. A message to a finished delegated task continues its native session in the same worktree; its reply arrives as a report in your inbox.",
    inputSchema: { to: z.string(), body: z.string().min(1), kind: z.enum(["message", "question", "answer"]).optional(), reply_to: z.string().optional(), request_id: z.string().optional() },
  }, async (p) => json(await callOp(getCtx(), "msg.send", p, msgDeps()) as Record<string, unknown>));
  server.registerTool("msg_inbox", { description: "Unread messages addressed to you.", inputSchema: {} },
    async () => json(await callOp(getCtx(), "msg.inbox", {}, msgDeps()) as Record<string, unknown>));
  server.registerTool("msg_wait", { description: "Block until a message or a reply arrives (timeout_s default 600, max 3000).", inputSchema: { reply_to: z.string().optional(), timeout_s: z.number().int().min(1).max(3000).optional() } },
    async (p) => json(await callOp(getCtx(), "msg.wait", p, msgDeps()) as Record<string, unknown>));
  server.registerTool("msg_log", { description: "A task's message thread.", inputSchema: { task: z.string() } },
    async (p) => json(await callOp(getCtx(), "msg.log", p, msgDeps()) as Record<string, unknown>));
  server.registerTool("msg_read", { description: "Mark your messages read so msg_wait blocks until new ones arrive.", inputSchema: { ids: z.array(z.string()).min(1) } },
    async (p) => json(await callOp(getCtx(), "msg.read", p, msgDeps()) as Record<string, unknown>));
  server.registerTool("tree_status", { description: "Turn state of every node in a task tree.", inputSchema: { task: z.string() } },
    async (p) => json(await callOp(getCtx(), "tree.status", p, msgDeps()) as Record<string, unknown>));
  server.registerTool("msg_close", { description: "Close a task you started for further messages. Records no review verdict.", inputSchema: { task: z.string() } },
    async (p) => json(await callOp(getCtx(), "msg.close", p, msgDeps()) as Record<string, unknown>));
  server.registerTool("msg_policy", {
    description: "The effective messaging guardrail, or which rule decides a hypothetical send (check).",
    inputSchema: { task: z.string().optional(), check: z.object({ from: z.string(), to: z.string(), kind: z.enum(MSG_KINDS), grant: z.boolean().optional() }).optional() },
  }, async (p) => json(await callOp(getCtx(), "msg.policy", p, msgDeps()) as Record<string, unknown>));

  // The request's own signal reaches the operation, so a wait stops when the client goes away.
  registerCanvasTools(server, async (op, params, signal) => {
    const viaService = op === "canvas.board.screenshot" || op === "canvas.check.run" || ((op === "canvas.board.set" || op === "canvas.board.add") && (params.status === "ready" || params.status === "approved"));
    // A planner-delegated executor (no work grant) runs canvas operations in its own process, under its scope (ruling P3-R9):
    // it sets `ready` from the findings the service stored, never runs checks or a plugin host here, and takes a screenshot here.
    if (viaService && inProcessExecutor(getCtx()) && op === "canvas.check.run") {
      throw new CoreError("not_allowed", "PACER_ROLE=executor: running the design checks is for the pacer service; ask the person or the planner to run them, and read the findings with canvas_findings.");
    }
    if (viaService && !inProcessExecutor(getCtx())) {
      // The service runs the browser and the check plugins, on the operator's token: the caller's own scope is checked here first.
      assertCallerCanInvoke(getCtx(), op, params);
      const client = await connectClient(getCtx(), { protocol: 3 }), stop = () => client.close();
      if (signal?.aborted) stop(); else signal?.addEventListener("abort", stop, { once: true });
      try { return await client.call(op, params); }
      finally { signal?.removeEventListener("abort", stop); client.close(); }
    }
    return callOp(signal ? { ...getCtx(), operation: { signal } } : getCtx(), op, params, msgDeps());
  });

  server.registerTool("task_stop", {
    description: "Stop a delegated task and kill its executor.",
    inputSchema: { task_id: z.string() },
  }, async ({ task_id }) => json(await callOp(getCtx(),"task.stop",{id:task_id}) as Record<string,unknown>));

  server.registerTool("report_limit", {
    description: "Tell pacer an executor hit its plan limit (seen outside pacer). It is skipped until `until` (unix seconds) or its cooldown.",
    inputSchema: { provider: z.string(), until: z.number().optional() },
  }, async ({ provider, until }) => {
    const ctx = getCtx();
    const r = core.limits.report(ctx, provider, until);
    return json({ provider: r.provider, exhausted_until: r.exhaustedUntil });
  });

  server.registerTool("task_request_review", {
    description: "Ask a human to decide about a completed result. Give the specific concern; this does not accept the work.",
    inputSchema: { task_id: z.string(), note: z.string().trim().min(1).max(2000), expect_rev: z.number().int().positive().optional() },
  }, async ({ task_id, note, expect_rev }) => json({ task: summarizeTask(core.tasks.requestReview(getCtx(), task_id, { note, expect_rev })) }));

  server.registerTool("task_review", {
    description: "Record your verdict on a delegated task's result after reviewing it (ground truth for pacer's routing benchmark).",
    inputSchema: { task_id: z.string(), verdict: z.enum(["accept", "reject", "send_back", "retry"]), executor: z.string().optional(), kind: z.enum(KINDS).optional(), note: z.string().optional(), expect_rev:z.number().int().positive().optional() },
  }, async ({ task_id, verdict, executor, kind, note, expect_rev }) => {
    const ctx = getCtx();
    if ((verdict === "send_back" || verdict === "retry") && isExecutorSession(ctx)) throw new Error(EXECUTOR_DELEGATE_ERROR);
    return json(await callOp(ctx,"task.review",{id:task_id,verdict,executor,kind,note,expect_rev},msgDeps()) as Record<string,unknown>);
  });

  server.registerTool("guard_feedback", {
    description: "Report that pacer's subagent guard decided wrongly (or rightly) for a given event.",
    inputSchema: { event_id: z.string(), correct: z.boolean(), note: z.string().optional() },
  }, async ({ event_id, correct, note }) => {
    appendLabel(getCtx(), { type: "guard_feedback", event_id, correct, note: note ?? null });
    return json({ recorded: true });
  });

  const guidance = "Always preview first and show the user the ranking change. Save only after the user agrees, with a reason. Never switch unless asked.";
  const nameSchema=z.string().regex(/^[a-z0-9][a-z0-9-]{0,39}$/);
  const existingNameSchema=z.string().min(1);
  const draftSchema=z.object({from:existingNameSchema,set:z.record(z.string(),z.json()).optional(),unset:z.array(z.string()).optional(),description:z.string().optional()});
  const safeStrategy=async(fn:()=>unknown|Promise<unknown>)=>{try{return json(await fn() as Record<string,unknown>);}catch(e){return {...json({error:(e as Error).message}),isError:true};}};
  server.registerTool("strategy_list",{description:"List strategies and their summaries. "+guidance,inputSchema:{}},async()=>safeStrategy(()=>({strategies:strategies.list(getCtx())})));
  server.registerTool("strategy_show",{description:"Show a strategy YAML and summary. "+guidance,inputSchema:{name:existingNameSchema}},async({name})=>safeStrategy(()=>strategies.show(getCtx(),name)));
  server.registerTool("strategy_preview",{description:"Validate a draft without writing; compare ranking and routing against current usage. "+guidance,inputSchema:{draft:draftSchema}},async({draft})=>safeStrategy(()=>strategies.preview(getCtx(),draft)));
  server.registerTool("strategy_save",{description:"Save a validated draft. Replacing the active strategy changes live routing and requires overwrite:true and activeOk:true. "+guidance,inputSchema:{name:nameSchema,draft:draftSchema,reason:z.string().min(1),overwrite:z.boolean().optional(),activeOk:z.boolean().optional(),who:z.string().min(1).optional().describe("Agent identity for the creation header")}},async({name,draft,reason,overwrite,activeOk,who})=>safeStrategy(()=>strategies.save(getCtx(),name,draft,reason,{overwrite,activeOk,who})));
  server.registerTool("strategy_use",{description:"Switch the active strategy only when explicitly asked. "+guidance,inputSchema:{name:existingNameSchema}},async({name})=>safeStrategy(async()=>({name,path:await strategies.use(getCtx(),name)})));

  addPluginTools(server, getCtx);
  return server;
}

export async function runMcpStdio(getCtx: () => Ctx = () => makeCtx(), opts: { assistant?: boolean } = {}): Promise<void> {
  await createMcpServer(getCtx, opts).connect(new StdioServerTransport());
}
