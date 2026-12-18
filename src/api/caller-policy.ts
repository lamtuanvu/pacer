import { isExecutorSession, isOrchestratorSession } from '../install/role';
import { requireWorkScope } from '../dispatch/work';
import { TASK_REVIEW_REFUSAL, TASK_REVIEW_VARIANTS_REFUSAL } from '../core/work';
import { RUN_GRANT_OPS, callerRunParticipant } from '../workflow/run-grant';
import { isRunReadOp } from '../workflow/run-read';
import { ApiError, type ApiErrorCode } from './client-types';
import { assertCanvasCall } from './ops-canvas';
import { PLUGIN_CALL_OPS } from './plugin-call-names';
import { CoreError } from '../core/errors';
import type { Ctx } from '../types';

export { TASK_REVIEW_REFUSAL, TASK_REVIEW_VARIANTS_REFUSAL };

/** Upgrade and reinstall operations. Owner-only: SEC-13 peer tiers must never list them. Refusing them for
 * delegated callers guards against accidental self-upgrade; it is not an authorization boundary against a
 * same-user agent, which can read the operator token.
 */
export const UPGRADE_OPERATIONS: readonly string[] = ['update.apply', 'service.install', 'service.handover', 'work.pause', 'work.resume'];
export const UPGRADE_REFUSAL = 'PACER_ROLE=executor: upgrades are not allowed from a delegated task.';
export function isUpgradeOperation(name: string): boolean {
  return UPGRADE_OPERATIONS.includes(name) || (name.startsWith('desktop.reconcile.') && name !== 'desktop.reconcile.status') || (name.startsWith('desktop.update.') && name !== 'desktop.update.status');
}

/** Workflow and run operations. Runs are frame-scoped work the person and the planner drive; an executor's
 *  workflow operations are step.result and step.artifact, which task identity gates in the ops themselves. */
export const WORKFLOW_OPS_REFUSAL = 'PACER_ROLE=executor: workflow and run operations are for the person and the planner; report your result with step.result.';
export function isWorkflowManagementOp(name: string): boolean {
  return name.startsWith('workflow.') || name.startsWith('run.');
}

export function executorMayReview(ctx: Ctx, params: Record<string, unknown>): boolean {
  const token = ctx.env.PACER_WORK_GRANT;
  const id = params?.id;
  if (!token || typeof id !== "string" || !id) return false;
  try {
    // review scope: id must be a strict descendant (child) of the granted task, never the task itself.
    requireWorkScope(ctx, token, id, true);
    return true;
  } catch {
    return false;
  }
}

/** Preserve caller role when a planner-owned daemon performs the operation. */
export function assertCallerCanInvoke(ctx: Ctx, name: string, params: Record<string, unknown>): void {
  // Orchestrator / run-grant sessions: only RUN_GRANT_OPS (API-5b). Checked before the
  // executor gate so a mis-set role cannot widen the surface.
  if (ctx.env.PACER_RUN_GRANT || isOrchestratorSession(ctx)) {
    if ((RUN_GRANT_OPS as readonly string[]).includes(name)) return;
    // Reads of run state are the participant route, not a write on the grant.
    if (isRunReadOp(name) && (ctx.env.PACER_RUN_GRANT || callerRunParticipant(ctx))) return;
    throw new ApiError('not_allowed', 'PACER_ROLE=orchestrator: only run-grant operations are allowed on this turn.');
  }
  if (!isExecutorSession(ctx)) return;
  if (isUpgradeOperation(name)) throw new ApiError('not_allowed', UPGRADE_REFUSAL);
  if (name.startsWith('session.agent.')) throw new ApiError('not_allowed', 'Executor sessions cannot manage interactive agents.');
  if (name.startsWith('assistant.')) throw new ApiError('not_allowed', 'PACER_ROLE=executor: executors cannot use the assistant or read its history.');
  if (isWorkflowManagementOp(name)) {
    if (isRunReadOp(name) && callerRunParticipant(ctx)) return;
    throw new ApiError('not_allowed', WORKFLOW_OPS_REFUSAL);
  }
  // The person's workflow decisions. The service answers a forwarded call as the person,
  // so an executor shell (role or task worktree) is refused here, before it is sent.
  if (name === 'step.retry' || name === 'step.skip' || name === 'question.answer') throw new ApiError('not_allowed', 'PACER_ROLE=executor: answering workflow questions and retrying or skipping steps are for the person and the planner.');
  if (name.startsWith('plugin.ui.') || name.startsWith('plugin.settings.')) throw new ApiError('not_allowed', 'PACER_ROLE=executor: plugin UI and settings are for the app and the operator, not executor sessions.');
  // Enabling, with or without a grant, undoes what the person chose: a grant outlives disabling, enabling ends a failing check plugin's hold on a board, and it installs the plugin's skills.
  if (name === 'plugin.enable') throw new ApiError('not_allowed', 'PACER_ROLE=executor: enabling a plugin, and granting it access, is for the person; a plugin they turned off stays off.');
  if (name === 'plugin.disable' || name === 'plugin.remove') throw new ApiError('not_allowed', 'PACER_ROLE=executor: turning plugins off or removing them is for the person; a check plugin that is off no longer holds a board back.');
  if (name === 'plugin.tool.allow') throw new ApiError('not_allowed', 'PACER_ROLE=executor: allowing planner sessions to use plugin tools and commands is for the person.');
  if (PLUGIN_CALL_OPS.includes(name) && !ctx.env.PACER_WORK_GRANT) throw new ApiError('not_allowed', 'PACER_ROLE=executor: an executor calls plugin tools and commands with its work grant.');
  if (name === 'dispatch.explain') throw new ApiError('not_allowed', 'PACER_ROLE=executor: route explanations are for planners and people; executors do not choose where work goes.');
  if (name === 'files.search') throw new ApiError('not_allowed', 'PACER_ROLE=executor: file search over registered repositories is for planners and people; work in your own worktree.');
  if (name === 'issue.import' || name === 'issue.search') throw new ApiError('not_allowed', 'PACER_ROLE=executor: issue import is for planners and people starting tasks; executors work from their brief.');
  if (name === 'machine.set' || name === 'machine.rotate') throw new ApiError('not_allowed', 'PACER_ROLE=executor: renaming or rotating this machine is for the operator, not executor sessions.');
  if (name === 'discovery.set' || name === 'discovery.respond' || name === 'discovery.network.set') throw new ApiError('not_allowed', 'PACER_ROLE=executor: pairing and LAN discovery settings are for the operator, not executor sessions.');
  if (name === 'task.clean' || name === 'task.prune') throw new ApiError('not_allowed', 'PACER_ROLE=executor: cleaning or pruning tasks, their worktrees and archives is for the person, not executor sessions.');
  if (name === 'task.hand_back') throw new ApiError('not_allowed', 'PACER_ROLE=executor: handing a taken-over task back is for the person driving it.');
  if (name === 'notifications.test' || name === 'notifications.ack' || name === 'notifications.request' || name === 'notifications.health' || name === 'setup.skip') throw new ApiError('not_allowed', 'PACER_ROLE=executor: notification prompts and the setup skip are for people, not executor sessions.');
  if (name === 'agent.undo' || name === 'agent.connect' || name === 'agent.disconnect') throw new ApiError('not_allowed', 'PACER_ROLE=executor: connecting, disconnecting or undoing agent integrations rewrites real agent folders; it is for the operator, not executor sessions.');
  if (name === 'task.review') {
    if (params?.verdict === 'send_back' || params?.verdict === 'retry') throw new ApiError('not_allowed', TASK_REVIEW_VARIANTS_REFUSAL);
    if (!executorMayReview(ctx, params)) throw new ApiError('not_allowed', TASK_REVIEW_REFUSAL);
  }
  // Canvas: approving is person-only and projects are limited to the executor's own worktree.
  // The service checks again, but a call forwarded on the operator token reaches it as a non-executor.
  if (name.startsWith('canvas.')) {
    try { assertCanvasCall(ctx, name, params, {}, true); }
    catch (e) { if (e instanceof CoreError) throw new ApiError(e.code as ApiErrorCode, e.message); throw e; }
  }
  const launches = ['account.usage.check', 'task.delegate', 'task.retry', 'task.retry_all', 'task.answer', 'task.send', 'session.create', 'session.resume', 'task.takeover', 'strategy.build', 'onboarding.try', 'doctor.fix.delegate'];
  if (launches.includes(name)) {
    throw new ApiError('not_allowed', 'PACER_ROLE=executor: pacer executors cannot delegate onward; complete the assigned task directly.');
  }
}
