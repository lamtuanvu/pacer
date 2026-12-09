import { z } from "zod";
import type { MethodDef } from "./protocol";
import { pluginName, type ContributionIssue } from "./tools-protocol";
import { WORKFLOW_NAME_GRAMMAR, WORKFLOW_NAME_MAX } from "./workflow-protocol";

export const CANVAS_CHECK_DEADLINE_MS = 10_000;
export const CANVAS_FINDINGS_MAX = 200;
export const CANVAS_FINDING_MESSAGE_MAX = 500;
/** One report per declared viewport and theme: at most 3 viewports x 2 themes. */
export const CANVAS_REPORTS_MAX = 6;
export const CANVAS_FINDING_SEVERITIES = ["block", "warn", "info"] as const;
export const CANVAS_VIEWPORTS = ["phone", "tablet", "desktop"] as const;
export const CANVAS_THEMES = ["light", "dark"] as const;

/** `contributes.canvasCheck`: the canvas kind this plugin checks. The core names no kind itself. */
export const canvasCheckContribution = z.object({
  kind: z.object({
    id: pluginName,
    title: z.string().min(1).max(64),
    /** Workflow the person can start for this kind: `<this plugin's id>/<workflow name>`. */
    startWorkflow: z.string().min(1).max(128).optional(),
    /** Workflows for a variant count (the run input `variants`), keyed "1" to "9", each `<this plugin's id>/<workflow name>`; `startWorkflow` is the default. */
    startVariants: z.record(z.string().regex(/^[1-9]$/), z.string().min(1).max(128)).optional(),
    /** One of this manifest's `mcpTools`: the tool that writes a build brief from approved boards. */
    handoffTool: pluginName.optional(),
  }).strict(),
}).strict();
export type CanvasCheckContribution = z.infer<typeof canvasCheckContribution>;

/** Why `startWorkflow` is not `<plugin id>/<name>` with a name in the workflow grammar, or undefined when it is. */
export function startWorkflowProblem(pluginId: string, value: string): string | undefined {
  const parts = value.split("/");
  const [owner, name] = parts;
  if (parts.length !== 2 || owner !== pluginId) return `startWorkflow is ${pluginId}/<workflow name>: a workflow of this plugin`;
  if (!name || name.length > WORKFLOW_NAME_MAX || !WORKFLOW_NAME_GRAMMAR.test(name)) return "the workflow name is 1-64 lowercase letters, digits, hyphens and underscores";
  return undefined;
}

/** Cross-field rules: the workflow is this plugin's, and the hand-off tool is one of this manifest's `mcpTools`. */
export function canvasCheckIssues(pluginId: string, contribution: CanvasCheckContribution, toolNames: ReadonlySet<string>): ContributionIssue[] {
  const issues: ContributionIssue[] = [];
  const { startWorkflow, startVariants, handoffTool } = contribution.kind;
  const base = ["contributes", "canvasCheck", "kind"];
  const problem = startWorkflow === undefined ? undefined : startWorkflowProblem(pluginId, startWorkflow);
  if (problem) issues.push({ path: [...base, "startWorkflow"], message: problem });
  for (const [count, workflow] of Object.entries(startVariants ?? {})) {
    const bad = startWorkflowProblem(pluginId, workflow);
    if (bad) issues.push({ path: [...base, "startVariants", count], message: bad.replace("startWorkflow", "a startVariants workflow") });
  }
  if (handoffTool !== undefined && !toolNames.has(handoffTool)) issues.push({ path: [...base, "handoffTool"], message: `handoffTool ${handoffTool} is not declared in contributes.mcpTools` });
  return issues;
}

const path = z.string().min(1).max(4096);
const report = z.object({ path, viewport: z.enum(CANVAS_VIEWPORTS), theme: z.enum(CANVAS_THEMES) }).strict();

export const canvasCheckParams = z.object({
  project: z.object({ id: z.string().min(1).max(64), name: z.string().min(1).max(200), kind: pluginName.optional() }).strict(),
  board: z.object({ id: z.string().min(1).max(128), file: z.string().min(1).max(256), viewport: z.enum(CANVAS_VIEWPORTS).optional() }).strict(),
  /** The board's content hash; findings are keyed to it. */
  hash: z.string().min(1).max(128),
  projectPath: path,
  boardPath: path,
  assetsPath: path.nullable(),
  /** Layout reports for the board, one per viewport and theme; empty when no renderer produced one. */
  reports: z.array(report).max(CANVAS_REPORTS_MAX),
}).strict();

export const canvasFinding = z.object({
  rule: z.string().min(1).max(128),
  severity: z.enum(CANVAS_FINDING_SEVERITIES),
  message: z.string().min(1).max(CANVAS_FINDING_MESSAGE_MAX),
  selector: z.string().min(1).max(1024).optional(),
  /** The report this finding comes from; absent when it holds for the board as such. */
  viewport: z.enum(CANVAS_VIEWPORTS).optional(),
  theme: z.enum(CANVAS_THEMES).optional(),
}).strict();
export const canvasCheckResult = z.object({ findings: z.array(canvasFinding).max(CANVAS_FINDINGS_MAX) }).strict();

export type CanvasCheckParams = z.infer<typeof canvasCheckParams>;
export type CanvasCheckResult = z.infer<typeof canvasCheckResult>;
export type CanvasFindingWire = z.infer<typeof canvasFinding>;

export const CANVAS_CHECK_METHODS: Record<string, MethodDef> = {
  "canvas.check": {
    description: "Check one canvas board. The host passes the board file, the shared assets folder and the layout reports it has; the plugin returns at most 200 findings. A late, failing or malformed check yields one `info` finding and never blocks the canvas; a `block` finding keeps the board from `ready` until the content changes or a person overrides it. The call may read only the board file, the reports it was given and the assets folder, for that call. A plugin that declares `canvas.projects` (with `fs.tree`) gets instead three read-only trees for that call: `project` (the board's project folder), `source` (the design system source the project links, only when it lies inside the project's repository) and `reports` (a private copy of the layout reports, whose `path` values name the copies); its `assetsPath` is null.",
    params: canvasCheckParams, result: canvasCheckResult, deadlineMs: CANVAS_CHECK_DEADLINE_MS,
  },
};
