import type { PluginManifest } from "@pacer/plugin";

/** The one place the design canvas kind is named. The core knows kinds only through a plugin's `canvasCheck` contribution. */
export const DESIGN_KIND = {
  id: "design", title: "Design",
  // The run's workflow, and the one for each variant count the person can pick (the frame has no per-branch condition: see workflows.ts).
  startWorkflow: "pacer-design/design",
  startVariants: { 1: "pacer-design/design-single", 2: "pacer-design/design", 3: "pacer-design/design-three" },
} as const;

/** The tools and, under the same names, the commands (`pacer x pacer-design <name>`). */
export const DESIGN_TOOLS = [
  { name: "system-read", summary: "Read a project's design system: tokens, components and rules", description: "Read the design system of a canvas project: its tokens, its components with an example file each, and its rules text.", properties: { project: { type: "string", description: "canvas project id" } }, required: ["project"] },
  { name: "system-init", summary: "Create, import or extract a project's design system", description: "Write system/ for a canvas project: create a neutral starter, import a token file, or extract tokens and components from a source in the repository.", properties: { project: { type: "string", description: "canvas project id" }, mode: { enum: ["create", "import", "extract"] }, from: { type: "string", description: "source folder or token file, for import and extract" }, force: { type: "boolean" } }, required: ["project", "mode"] },
  { name: "check", summary: "Run the design checks on a project's boards", description: "Run the deterministic design checks on a canvas board and return the findings.", properties: { project: { type: "string", description: "canvas project id" }, board: { type: "string", description: "board id; every board when omitted" } }, required: ["project"] },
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
