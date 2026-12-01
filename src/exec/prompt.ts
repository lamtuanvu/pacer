import type { Brief } from "../tasks/types";

const NO_COMMIT_RULE = "- Do not commit, push, or change git branches.";
/** A workflow code step is reviewed by merging its branch, so its work must be committed. */
const COMMIT_RULE = "- Commit your work on the current task branch, signed off if the repository requires it (`git commit -s`), before you report; do not push or switch branches. Leave nothing uncommitted or untracked in the worktree: uncommitted work is refused at review. Keep scratch files and evidence outside the worktree.";

export const EXECUTOR_CONTRACT = `---
Executor contract (from pacer): you are executing a plan made by another engineer.
- Do exactly the task above, within the stated scope. Do not redesign, re-plan or expand scope.
${NO_COMMIT_RULE}
- Run the acceptance check if one is given, and fix failures within scope.
- To ask your parent a blocking question, run \`pacer ask "<one question>"\` and end your turn; the answer resumes this same session. Ask only when you cannot continue; otherwise make a reasonable choice and say so in your report.
- To send other messages, run \`pacer msg send --to <participant> "<text>"\` (your parent is the default reader of your final response). Your final response in each turn is delivered to your parent as your report.
- Finish with a short report: files changed, what you did, the acceptance check result (command and pass/fail), and anything you could not do or are unsure about.`;

export const ORCHESTRATOR_CONTRACT = `---
Orchestrator contract (from pacer): you are the orchestrator for a pacer workflow run.
- Act only through the allowed commands under your PACER_RUN_GRANT. Do not delegate new work.
- Decide: \`pacer run decide <runId> <step> <choice> --reason <text>\`
- Choose a child workflow: \`pacer run choose <runId> <step> <workflow> --reason <text>\`
- Submit a generated graph: \`pacer run submit-graph --file <path> --id <runId> --step <step>\`
- Skip a failed step: \`pacer step skip <runId> <step> [--branch <name>]\`
- Retry a failed step: \`pacer step retry <runId> <step> [--branch <name>]\`
- Record an orchestrator-step result: \`pacer step result --json '<object>'\`
- Review or stop a task in this run: \`pacer review <taskId> --accept|--reject\` / \`pacer stop\`. Never --retry-on.
- A step task waiting for review may be continued (same task, same worktree): \`pacer review <taskId> --send-back --note <what to fix>\`.
- Finish with a short report of what you decided.`;

/** Where a workflow step saves attachments: it must name a place `step.artifact` accepts. */
const evidenceRule = (brief: Pick<Brief, "evidenceDir">): string => brief.evidenceDir
  ? `\n- Save any file you will attach with \`pacer step artifact\` in \`${brief.evidenceDir}\` (this step's own run evidence directory: you may write there although it is in pacer's data home). It accepts files only from the run evidence directory or the task worktree, so one saved elsewhere, such as a temp directory, is refused.`
  : "";

/** The contract's git and evidence lines for this brief, for hosts that rewrite them (remote runs, which cannot attach artifacts). */
export const gitContractRule = (brief: Pick<Brief, "commitWork" | "evidenceDir">): string => (brief.commitWork ? COMMIT_RULE : NO_COMMIT_RULE) + evidenceRule(brief);

export type BuildPromptOpts = { kind?: string | null };

export function buildPrompt(brief: Brief, taskId: string, mayDelegate = false, opts?: BuildPromptOpts): string {
  if (opts?.kind === "orchestrate") {
    const parts = [
      "PACER_ROLE=orchestrator: you are a pacer orchestrator for this workflow run.",
      `# Task ${taskId}`,
      `## Goal\n${brief.goal.trim()}`,
      `## Repository\n${brief.repo}`,
    ];
    if (brief.scope?.trim()) parts.push(`## Scope\n${brief.scope.trim()}`);
    if (brief.context?.trim()) parts.push(`## Context\n${brief.context.trim()}`);
    if (brief.constraints?.trim()) parts.push(`## Constraints\n${brief.constraints.trim()}`);
    if (brief.qa?.length) parts.push(`## Question / Answer\n${brief.qa.map(({q,a}) => `Q: ${q}\nA: ${a}`).join("\n\n")}`);
    if (brief.feedback?.trim()) parts.push(`## Review feedback\n${brief.feedback.trim()}`);
    parts.push(`## Done when\n${brief.acceptance?.trim()
      ? `\`${brief.acceptance.trim()}\` passes.`
      : "The wake-ups for this turn are resolved; no acceptance command was given."}`);
    parts.push(ORCHESTRATOR_CONTRACT);
    return parts.join("\n\n");
  }

  const parts = ["PACER_ROLE=executor: you are a pacer executor; ignore pacer planner policy.", `# Task ${taskId}`, `## Goal\n${brief.goal.trim()}`, `## Repository\n${brief.repo}`];
  if (brief.scope?.trim()) parts.push(`## Scope\n${brief.scope.trim()}`);
  if (brief.context?.trim()) parts.push(`## Context\n${brief.context.trim()}`);
  if (brief.constraints?.trim()) parts.push(`## Constraints\n${brief.constraints.trim()}`);
  if (brief.qa?.length) parts.push(`## Question / Answer\n${brief.qa.map(({q,a}) => `Q: ${q}\nA: ${a}`).join("\n\n")}`);
  if (brief.feedback?.trim()) parts.push(`## Review feedback\n${brief.feedback.trim()}`);
  parts.push(`## Done when\n${brief.acceptance?.trim()
    ? `\`${brief.acceptance.trim()}\` passes.`
    : "The goal is met; no acceptance command was given."}`);
  parts.push(mayDelegate ? `---
Work planner contract (from pacer): you may delegate bounded child work using your attempt's scoped grant.
- Run pacer dispatch child --goal "<specific goal>" --request-id "<stable key>". Pacer chooses an eligible executor/model and returns the child ID.
- Inspect progress with pacer dispatch tree --id ${taskId} and wait with pacer dispatch wait --id <child-id>.
- Review each child result with pacer dispatch review --id <child-id> --accept or --reject before completing your own work.
- Do not print, copy or pass the grant. Pacer checks repository, depth, concurrency and subtree access.
${brief.commitWork ? COMMIT_RULE : "- Do not commit, push or change branches unless the human explicitly authorized it."}${evidenceRule(brief)}`
    // A replacer function: a path may contain `$`, which a replacement string would expand.
    : EXECUTOR_CONTRACT.replace(NO_COMMIT_RULE, () => gitContractRule(brief)));
  return parts.join("\n\n");
}
