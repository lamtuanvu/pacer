import { OP_SCHEMAS } from "@pacer/protocol-schema/client/ops";
import { id } from "@pacer/protocol-schema/client/op-schemas/session";
import { agentSessionOps } from "./ops-agent-sessions";
import { z } from "zod";
import type { OpDef } from "./ops";
import { sessionInfo, openSession } from "../session/service";
import { handBackTask, takeoverTask } from "../session/takeover";
import { callerIdentity } from "../session/send";
import { createConversation, requireConversation } from "../session/create";
import { prepareSession } from "../session/capabilities";
import {
  createDraft,
  listAttachments,
  claimAttachments,
  resolveAttachments,
} from "../attachments/store";
import { prepareAgentAttachment } from "../plugins/agent-session";
import { admissionCtx, prepareDelegate, launchTaskRunner, spawnRunner, taskStop } from "../tasks/api";
import { withWork } from "../update/desktop/admission";
import { readTask, withTaskLock, updateTask } from "../tasks/store";
import { CoreError } from "../core/errors";
import { pidAlive } from "../link/store";
import { readSessionFile } from "../session/files";

const op = <P extends z.ZodTypeAny>(def: OpDef<P>) => def as unknown as OpDef;
export const sessionOps: Record<string, OpDef> = {
  ...agentSessionOps,
  "session.file.read": op({ ...OP_SCHEMAS["session.file.read"], handler: (ctx, p) => readSessionFile(ctx, p) }),
  "session.draft.create": op({ ...OP_SCHEMAS["session.draft.create"], handler: (ctx) => createDraft(ctx) }),
  "session.prepare": op({ ...OP_SCHEMAS["session.prepare"], handler: (ctx, p) => prepareSession(ctx, p) }),
  "session.create": op({ ...OP_SCHEMAS["session.create"], handler: (ctx, p, deps) =>
      createConversation(ctx, p, { spawnRunner: deps.spawnRunner }) }),
  "session.context": op({ ...OP_SCHEMAS["session.context"], handler: ctxWithId }),
  "session.end": op({ ...OP_SCHEMAS["session.end"], handler: (ctx, p) => {
      const task = requireConversation(ctx, p.id);
      if (task.rev !== p.expect_rev)
        throw new CoreError(
          "conflict",
          "Session changed; refresh and try again",
        );
      const stopped = taskStop(ctx, p.id);
      if (stopped?.stopPending) return stopped;
      return updateTask(ctx, p.id, (t) => {
        t.conversation = {
          ...t.conversation,
          activity: "ended",
          endReason: "user",
        };
      });
    } }),
  "session.resume": op({ ...OP_SCHEMAS["session.resume"], handler: async (ctx, p, deps) => withWork(ctx,{kind:"operation",id:p.id,label:"Resuming interactive session"},async()=>{
      const task = requireConversation(ctx, p.id);
      if (
        task.rev !== p.expect_rev ||
        ["queued", "running"].includes(task.state)
      )
        throw new CoreError(
          "conflict",
          "Session is active or changed; refresh and try again",
        );
      if (
        (task.runnerPid && pidAlive(task.runnerPid)) ||
        (await sessionInfo(ctx, p.id, undefined, false)).live
      )
        throw new CoreError(
          "conflict",
          "The previous session is still stopping; wait and try again",
        );
      const identity =
        task.conversation?.agentSessionId ?? task.run?.agentSession?.id;
      if (!identity)
        throw new CoreError(
          "not_allowed",
          "The agent did not report a resumable session identity",
        );
      const prepared = await prepareSession(ctx, {
        repo: task.repo?.key ?? task.brief.repo,
      });
      const executor = prepared.executors.find(
        (e) => e.id === task.requestedExecutor,
      );
      if (!executor?.available || !executor.capabilities.resume)
        throw new CoreError(
          "not_allowed",
          executor?.reason ?? "Resume is unavailable for this agent",
        );
      const mode=task.placement?.mode??task.run?.mode??(task.placement?.requested==="new"?"new":"current");
      let currentPreparation=prepared;
      const admission=await prepareDelegate(admissionCtx(ctx),{
        brief:task.brief,kind:null,executor:task.requestedExecutor,worktree:mode,repoRef:prepared.repo,repoValidated:true,admissionTaskLock:p.id,
        admissionContext:()=>JSON.stringify({task:readTask(ctx,p.id),preparation:currentPreparation}),
      },deps.spawnRunner??spawnRunner,undefined,()=>"conversation-resume",candidate=>candidate.kind===null&&candidate.executor===task.requestedExecutor&&candidate.worktree===mode);
      if(admission.policies) currentPreparation=await prepareSession(admissionCtx(ctx),{repo:task.repo?.key??task.brief.repo});
      if((await sessionInfo(admissionCtx(ctx),p.id,undefined,false)).live) throw new CoreError("conflict","The previous session is still active");
      return admission.consume(({revalidate})=>{
      revalidate();
      withTaskLock(ctx,p.id,()=>{
       revalidate();
       updateTask(admissionCtx(ctx), p.id, (t) => {
        if (t.rev !== p.expect_rev)
          throw new CoreError("conflict", "Session changed");
        t.state = "queued";
        t.conversation = { activity: "starting", agentSessionId: identity };
        delete t.result;
        delete t.run;
        delete t.runnerPid;
        delete t.queue;
       });
      });
      try {
        launchTaskRunner(ctx, p.id, deps.spawnRunner ?? spawnRunner);
      } catch (error) {
        updateTask(ctx, p.id, (t) => {
          t.state = "failed";
          t.run = task.run;
          t.result = task.result;
          t.conversation = {
            ...task.conversation,
            activity: "ended",
            endReason: "failure",
          };
        });
        throw new CoreError(
          "not_allowed",
          "Could not launch the resumed session",
          String(error),
        );
      }
      return { task_id: p.id, state: "queued" };
      });
    }) }),
  "session.attachment.prepare": op({ ...OP_SCHEMAS["session.attachment.prepare"], handler: async (ctx, p) => {
      const task = requireConversation(ctx, p.id);
      if (!task.sessionDraftId || task.state !== "running")
        throw new CoreError("conflict", "Session is not running");
      claimAttachments(ctx, {
        ids: [p.attachmentId],
        draftId: task.sessionDraftId,
        taskId: p.id,
      });
      const prepared = await prepareSession(ctx, {
        repo: task.repo?.key ?? task.brief.repo,
      });
      const executor = prepared.executors.find(
        (e) => e.id === task.requestedExecutor,
      );
      if (!executor)
        throw new CoreError("unknown_executor", "Executor no longer exists");
      return prepareAgentAttachment(ctx, {
        agent: executor.agent,
        version: executor.version,
        workspace: task.worktree ?? task.brief.repo,
        attachment: resolveAttachments(ctx, p.id, [p.attachmentId])[0]!,
        phase: "live",
      });
    } }),
  "task.takeover": op({ ...OP_SCHEMAS["task.takeover"], handler: (ctx, p) => takeoverTask(ctx, p.id) }),
  "task.hand_back": op({ ...OP_SCHEMAS["task.hand_back"], handler: (ctx, p, deps) => handBackTask(ctx, p.id, callerIdentity(ctx, deps.client, deps.clientInstance)) }),
  "task.session": op({ ...OP_SCHEMAS["task.session"], handler: (ctx, p) => sessionInfo(ctx, p.id) }),
  "task.attach": op({ ...OP_SCHEMAS["task.attach"], handler: (ctx, p) => openSession(ctx, p.id, p.target) }),
};

function ctxWithId(ctx: import("../types").Ctx, p: { id: string }) {
  const task = requireConversation(ctx, p.id);
  return {
    draftId: task.sessionDraftId,
    attachments: task.sessionDraftId
      ? listAttachments(ctx, task.sessionDraftId)
      : [],
    rev: task.rev,
  };
}
