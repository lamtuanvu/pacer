import type { PluginManifest } from "@pacer/plugin";

/** The one place the design canvas kind is named. The core knows kinds only through a plugin's `canvasCheck` contribution. */
export const DESIGN_KIND = {
  id: "design", title: "Design",
  // The run's workflow, and the one for each variant count the person can pick (the frame has no per-branch condition: see workflows.ts).
  startWorkflow: "pacer-design/design",
  startVariants: { 1: "pacer-design/design-single", 2: "pacer-design/design", 3: "pacer-design/design-three" },
  // The tool canvas.kind.build calls for the build brief and acceptance points.
  handoffTool: "handoff",
} as const;

/** The tools and, under the same names, the commands (`pacer x pacer-design <name>`). */
export const DESIGN_TOOLS = [
  { name: "system-read", summary: "Read a project's design system: tokens, components and rules", description: "Read the design system of a canvas project: its tokens, its components with an example file each, and its rules text.", properties: { project: { type: "string", description: "canvas project id" } }, required: ["project"] },
  { name: "system-init", summary: "Create, import or extract a project's design system", description: "Write system/ for a canvas project: create a neutral starter, import a token file, or extract tokens and components from a source in the repository.", properties: { project: { type: "string", description: "canvas project id" }, mode: { enum: ["create", "import", "extract"] }, from: { type: "string", description: "source folder or token file, for import and extract" }, force: { type: "boolean" } }, required: ["project", "mode"] },
  { name: "check", summary: "Run the design checks on a project's boards", description: "Run the deterministic design checks on a canvas board and return the findings.", properties: { project: { type: "string", description: "canvas project id" }, board: { type: "string", description: "board id; every board when omitted" } }, required: ["project"] },
  { name: "handoff", summary: "Write a build brief and acceptance points from approved boards", description: "Write handoff/<board>.md and handoff/<board>.accept.json in a canvas project for boards a person approved: what to build, the tokens and components to use, and measurable acceptance points taken from the board's layout report. With write false, nothing is written and the files come back in the result (files), for a build run that commits them on its own branch.", properties: { project: { type: "string", description: "canvas project id" }, boards: { type: "array", items: { type: "string" }, description: "board ids; every approved board when omitted" }, write: { type: "boolean", description: "false returns the files instead of writing them; true when omitted" } }, required: ["project"] },
  { name: "verify", summary: "Compare a built screen on a loopback URL with its board", description: "Load a built screen at http://127.0.0.1:<port>/, http://[::1]:<port>/ or http://localhost:<port>/ (never a port pacer itself uses) in pacer's own headless browser, measure it as a board is measured, and compare it with the acceptance points of the board's handoff (handoff/<board>.accept.json). Returns the differences (missing elements, style and text) and the paths of two pictures, the built screen and the board. Only the points are compared. Never changes product code. Refused when the handoff is out of date; run handoff again. After a build, pass run to check the run's worktree.", properties: { project: { type: "string", description: "canvas project id" }, board: { type: "string", description: "board id that was handed off" }, url: { type: "string", description: "address of the running screen, http://127.0.0.1:<port>/... or http://localhost:<port>/..." }, viewport: { type: "object", description: "width and height in pixels; the handoff's own when omitted", properties: { w: { type: "integer" }, h: { type: "integer" } }, required: ["w", "h"], additionalProperties: false }, theme: { enum: ["light", "dark"] }, run: { type: "string", description: "a build run id: read the board and its handoff in that run's worktree instead of your checkout (a person or planner; an executor always reads its own worktree)" } }, required: ["project", "board", "url"] },
  { name: "critique-rubric", summary: "Print the rubric a design critic follows", description: "The rubric a critic scores a board by: what to look at, a pass question and a score from 1 to 5 for each.", properties: {}, required: [] },
] as const;

export const manifest = {
  id: "pacer-design",
  version: "0.1.0",
  publisher: "pacer",
  host: ">=1.13.0",
  contributes: {
    canvasCheck: { kind: DESIGN_KIND },
    mcpTools: DESIGN_TOOLS.map(tool => ({ name: tool.name, description: tool.description, inputSchema: { type: "object", properties: tool.properties, required: [...tool.required], additionalProperties: false } })),
    commands: DESIGN_TOOLS.map(tool => ({ name: tool.name, summary: tool.summary })),
    // One template, three variant counts (the frame has no per-branch condition and takes no run input but the brief): see index.ts.
    workflow: { design: { title: "Design" }, "design-single": { title: "Design, one variant" }, "design-three": { title: "Design, three variants" } },
    agentSkill: { skills: [{ name: "pacer-design", description: "Design boards on pacer's canvas with a design system, check them, and revise them with the person's comments.", file: "skill/design.md" }] },
  },
  // `canvas.projects` grants the registered canvas project folders (and the design system sources they link) to one call, through `fs.tree`.
  // For `canvas.check` it grants the board's project folder, the linked source and the layout reports, read only.
  capabilities: [{ name: "fs.tree" }, { name: "canvas.projects" }],
  reentrant: true,
  tier: "free",
} satisfies PluginManifest;
