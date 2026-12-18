import { schema, type OpSchema } from "./types";
import { RUN_PRIORITIES } from "../params/workflow-priority";
import { answerNoteSchema, questionInputSchema } from "../params/workflow-question-schema";
import { SUMMARY_MAX_BYTES } from "../params/workflow-summary";
import { z } from "zod";

const runId = z.string().regex(/^run_[a-z2-7]{10}$/);

const questionId = z.string().regex(/^q_[a-z2-7]{10}$/);

const workflowRef = z.string().min(1).max(256);

const status = z.enum(["running", "waiting", "done", "failed", "stopped"]);

// A workflow file's text is capped at 256 KiB like other free-text bodies.
const source = z.string().min(1).max(256 * 1024);

export const workflowOps = {
  "workflow.validate": schema({ description: "Validate a workflow file's text without storing it. Returns every error at once with its path. A resolved run participant may validate.", params: z.object({ source }) }),
  "workflow.add": schema({ description: "Install a workflow version from its file text. The same id@version with identical text is a no-op; different text is a conflict.", params: z.object({ source }) }),
  "workflow.list": schema({ description: "Installed workflow definitions, oldest first. Each entry includes origin (manual or plugin:<id>@<version>) and whether it is disabled. A resolved run participant may list them.", params: z.object({}) }),
  "run.start": schema({ description: "Start a run of an installed workflow for one brief and repository; the entry step becomes an ordinary task. Pass workflow `auto` to start the configured router (strategy workflows.router, default pacer-dev/router).", params: z.object({
      workflow: workflowRef,
      repo: z.string().min(1).max(4096),
      brief: z.string().min(1).max(8000),
      title: z.string().min(1).max(120).optional(),
      priority: z.enum(RUN_PRIORITIES).optional(),
      publish: z.literal("draft").optional(),
    }) }),
  "run.get": schema({ description: "One run with its step instances and generated graph versions. When the exact workflow@version definition is stored, the result includes additive `definition` `{ entry, edges[{ from, to, when?, maxLoops? }], steps{ id: { type, branches? } } }` (fanout steps carry `branches`); the field is omitted when that version is missing. A step whose task recorded a tool route includes additive `routing` `{ chosen, why, missing, qualified }`. Person, a live run grant (own tree), or a resolved run participant. Another run is included only when the reader's messaging policy and that run's tree or project policy both allow run_peer. The project key is the one stored on the run at creation (`projectKey`, or `unresolved`). The read uses only that stored key and does not probe the checkout. An unresolved reader or destination, including a run with no stored key, is denied fail-closed instead of the global rules; the error stays `unknown run <id>` with hint `Cross-run read denied: project identity is unresolved`. The decision log is included only for the person.", params: z.object({ id: runId }) }),
  "run.list": schema({ description: "Runs, oldest first, optionally filtered by status. A resolved run participant sees runs in their own tree, and a foreign run only when both their messaging policy and that run's tree or project policy allow run_peer. The decision uses the project key stored at creation. An unresolved reader or destination is omitted (fail closed) instead of using global rules. List and get use the same decision, and neither probes a repository.", params: z.object({ status: status.optional() }) }),
  "run.answer": schema({ description: "Answer a waiting human step or approve/revise a generated graph. Requires the run's current rev.", params: z.object({
      id: runId,
      step: z.string().min(1).max(128),
      answer: z.string().min(1).max(4000),
      note: answerNoteSchema.optional(),
      expect_rev: z.number().int().positive(),
    }) }),
  "run.stop": schema({ description: "Stop a run and its running step tasks. Requires the run's current rev.", params: z.object({ id: runId, expect_rev: z.number().int().positive() }) }),
  "step.result": schema({ description: "Record the calling executor's structured result for its workflow step task, validated at once; once per step, before the task settles.", params: z.object({ result: z.record(z.string(), z.json()) }) }),
  "step.artifact": schema({ description: "Attach a file from the calling step task's worktree or evidence directory to the run's artifact store. Own step only; 10 MiB per file, 200 MiB per run.", params: z.object({ path: z.string().min(1).max(4096), label: z.string().min(1).max(256) }) }),
  "step.skip": schema({ description: "Skip a failed step. A held (review-rejected) fan-out branch is marked done as skipped and goes through its join; an ordinary failed fan-out branch is only dismissed (wake clears, branch stays failed, join unchanged); a non-fan-out failure is marked done as skipped and advances. Pass branch when several fan-out failures are open. The person passes the run's current rev; a live run grant may skip a step of its own run. Result is the run plus additive `action` `{ mode: dismiss|skip, step, branch?, attempt }` naming the row acted on.", params: z.object({
      id: runId,
      step: z.string().min(1).max(128),
      branch: z.string().min(1).max(128).optional(),
      expect_rev: z.number().int().positive().optional(),
    }) }),
  "step.retry": schema({ description: "Retry a failed step, or a failed fan-out branch while its join waits, with a new attempt (branch-only for fan-out). Pass branch when several fan-out failures are open. The person passes the run's current rev; a live run grant may retry a step of its own run. Result is the run plus additive `action` `{ mode: retry, step, branch?, attempt }` naming the row acted on.", params: z.object({
      id: runId,
      step: z.string().min(1).max(128),
      branch: z.string().min(1).max(128).optional(),
      expect_rev: z.number().int().positive().optional(),
    }) }),
  "run.set_auto": schema({ description: "Turn auto mode on or off for a run, or mark auto steps must for this run. Person only; there is no way to loosen a must.", params: z.object({
      id: runId,
      auto: z.boolean().optional(),
      strict_steps: z.array(z.string().min(1).max(128)).optional(),
      expect_rev: z.number().int().positive(),
    }).refine(p => p.auto !== undefined || p.strict_steps !== undefined, {
      message: "auto or strict_steps is required",
    }) }),
  "run.set_budget": schema({ description: "Raise or change the run's orchestrator and message turn budgets. Person only.", params: z.object({
      id: runId,
      orchestrator_turns: z.number().int().positive().optional(),
      message_turns: z.number().int().positive().optional(),
      expect_rev: z.number().int().positive(),
    }).refine(p => p.orchestrator_turns !== undefined || p.message_turns !== undefined, {
      message: "orchestrator_turns or message_turns is required",
    }) }),
  "run.set_priority": schema({ description: "Set a run's priority (urgent|normal|background). Person only. Re-prioritizes the run's queued step tasks.", params: z.object({
      id: runId,
      priority: z.enum(RUN_PRIORITIES),
      expect_rev: z.number().int().positive(),
    }) }),
  "run.pause": schema({ description: "Pause a run at the next step boundary. Person only. Running steps finish.", params: z.object({ id: runId, expect_rev: z.number().int().positive() }) }),
  "run.resume": schema({ description: "Resume a person-paused run. Person only. A pacing pause returns if the mode still requires it.", params: z.object({ id: runId, expect_rev: z.number().int().positive() }) }),
  "run.seen": schema({ description: "Mark that the person opened a run. Writes a returned wake-up when something changed since last look and no fresher summary exists. Person/client only; not a run-grant op.", params: z.object({ id: runId }) }),
  "run.retry_orchestrator": schema({ description: "Clear a blocked orchestrator after repeated failures so the next tick can start a turn. Person only. Does not clear a budget block — use run.set_budget.", params: z.object({ id: runId, expect_rev: z.number().int().positive() }) }),
  "run.set_planner": schema({ description: "Queue a planner switch for the next orchestrator turn. Person only. Validated against PLANNERS.", params: z.object({
      id: runId,
      planner: z.string().min(1).max(64),
      expect_rev: z.number().int().positive(),
    }) }),
  "run.choose": schema({ description: "Choose a child workflow for a choose_workflow step under a live run grant.", params: z.object({
      id: runId,
      step: z.string().min(1).max(128),
      workflow: z.string().min(1).max(256),
      reason: z.string().min(1).max(4000),
    }) }),
  "run.decide": schema({ description: "Answer an auto human step or auto graph approval under a live run grant, or write a since-you-last-looked summary (kind: summary). Never answers a must step.", params: z.union([
      z.object({
        id: runId,
        kind: z.literal("summary"),
        summary: z.string().min(1).superRefine((s, issueCtx) => {
          // Must match SUMMARY_MAX_BYTES so the op refuses what storage would truncate.
          if (Buffer.byteLength(s, "utf8") > SUMMARY_MAX_BYTES) {
            issueCtx.addIssue({ code: z.ZodIssueCode.custom, message: `Summary exceeds ${SUMMARY_MAX_BYTES} bytes UTF-8` });
          }
        }),
        reason: z.string().min(1).max(4000).optional(),
      }),
      z.object({
        id: runId,
        step: z.string().min(1).max(128),
        choice: z.string().min(1).max(4000),
        reason: z.string().min(1).max(4000),
        kind: z.literal("decide").optional(),
      }),
    ]) }),
  "run.submit_graph": schema({ description: "Submit a generated sub-workflow for a waiting generate step under a live run grant.", params: z.object({
      id: runId,
      step: z.string().min(1).max(128),
      source: z.union([
        z.string().min(1).max(256 * 1024),
        z.record(z.string(), z.unknown()).superRefine((obj, ctx) => {
          const bytes = Buffer.byteLength(JSON.stringify(obj), "utf8");
          if (bytes > 256 * 1024) {
            ctx.addIssue({
              code: "custom",
              message: `object-form source is ${bytes} bytes; max is ${256 * 1024}`,
            });
          }
        }),
      ]),
    }) }),
  "run.sync_base": schema({ description: "Merge the base branch tip into the run branch under the merge lock. Person or a live run grant for this run.", params: z.object({ id: runId, expect_rev: z.number().int().positive() }) }),
  "run.publish": schema({ description: "Push the run branch and open a PR when the publishing gate allows it. Person or a live run grant for this run; executors refused.", params: z.object({
      id: runId,
      draft: z.boolean(),
      title: z.string().min(1).max(256),
      body: z.string().max(60 * 1024),
      expect_rev: z.number().int().positive(),
    }) }),
  "run.cleanup": schema({ description: "Person-only: remove leftover integration worktree and optionally delete the local run branch. Never touches remotes.", params: z.object({
      id: runId,
      delete_branch: z.boolean(),
      expect_rev: z.number().int().positive(),
    }) }),
  "question.ask": schema({ description: "Ask a structured run question from an executor step or the orchestrator grant.", params: questionInputSchema.extend({
      stepId: z.string().min(1).max(128).optional(),
      attempt: z.number().int().positive().optional(),
      branch: z.string().min(1).max(128).optional(),
      runId: runId.optional(),
    }).strict() }),
  "question.answer": schema({ description: "Answer a structured run question as the current answerer (person or orchestrator grant).", params: z.object({
      id: questionId,
      answer: z.string().min(1).max(2000),
      note: answerNoteSchema.optional(),
      expect_rev: z.number().int().positive(),
    }) }),
  "question.escalate": schema({ description: "Escalate an open orchestrator-answerer question to the person with a suggested answer.", params: z.object({
      id: questionId,
      suggested: z.string().min(1).max(4000),
      reason: z.string().min(1).max(4000),
      expect_rev: z.number().int().positive(),
    }) }),
  "question.get": schema({ description: "Read one structured run question by id. A question a human step pointed at a canvas project carries link: { canvas } with the project id.", params: z.object({ id: questionId }) }),
  "question.list": schema({ description: "List structured run questions, optionally for one run. A question a human step pointed at a canvas project carries link: { canvas } with the project id.", params: z.object({
      run: runId.optional(),
      status: z.enum(["open", "answered", "withdrawn"]).optional(),
    }) }),
  "question.convert_prompt": schema({ description: "Convert a step task's prompt-wait mark into a structured question. Never types into the terminal.", params: z.object({ id: z.string().min(1).max(128) }) }),
} as const satisfies Record<string, OpSchema>;
