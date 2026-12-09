/**
 * Canvas kinds: what a plugin's `canvasCheck` contribution names (for example a design kind), and the one step that turns one on. The
 * core names no kind; every id, title and tool here comes from a plugin manifest.
 *
 * Turning a kind on is the person's single consent. It does three things together, and turning it off undoes them:
 *   1. enables the plugin, which records the grant of its capabilities (including `canvas.projects`);
 *   2. lets planner sessions list its tools and run its commands (`plugin.tool.allow`, ruling P3-R16);
 *   3. installs the plugin's skills into each connected harness, through the installer transaction.
 * A delegated agent gets none of this: no work grant opens plugin tools to it here.
 */
import { CoreError } from "../core/errors";
import { publishConfigChange } from "../core/events";
import { readManifest } from "../install/manifest";
import { installedSkillName } from "../plugins/agent-skill-protocol";
import { pluginRegistry } from "../plugins";
import { linkedSourcePath } from "../plugins/canvas-grant";
import { plannerToolPlugins, setPlannerTools } from "../plugins/tool-consent";
import { PLUGIN_ID, pluginMcpName } from "../plugins/tools-protocol";
import type { PluginManifest } from "../plugins/protocol";
import type { Ctx } from "../types";
import { listProjects } from "./store";

export interface KindInfo {
  kind: string;
  title: string;
  /** The plugin that checks and serves this kind. */
  plugin: string;
  /** The plugin's state: `disabled` until the person turns the kind on. */
  state: string;
  /** On means the plugin is enabled and planner sessions may use its tools and commands. */
  enabled: boolean;
  /** Tool names planner sessions list (`plugin__<plugin>__<tool>`); none while the kind is off. */
  tools: string[];
  /** Commands planner sessions run with `pacer x <plugin> <command>`; none while the kind is off. */
  commands: string[];
  /** Names of the skills the plugin installs, and whether each is in a connected harness now. */
  skills: { name: string; installed: boolean }[];
  startWorkflow?: string;
  /** The workflow for each variant count the person can pick (`startWorkflow` is the default). */
  startVariants?: Record<string, string>;
  handoffTool?: string;
}

const ENABLED_STATES = new Set(["idle", "starting", "ready", "failing"]);
const SKILL_FILE = (name: string) => new RegExp(`/skills/${name}/SKILL\\.md$`);

/** Install records: the pacer skill's folder in each connected harness, from which a plugin skill's place follows. */
function harnessSkillFiles(ctx: Ctx, installedName: string): { harness: string; file: string }[] {
  let planners: ReturnType<typeof readManifest>["planners"];
  try { planners = readManifest(ctx).planners; } catch { return []; }
  const out: { harness: string; file: string }[] = [];
  for (const [harness, record] of Object.entries(planners)) {
    const own = record.files.find(file => /\/skills\/pacer\/SKILL\.md$/.test(file.path));
    if (own) out.push({ harness, file: own.path.replace(/\/skills\/pacer\/SKILL\.md$/, `/skills/${installedName}/SKILL.md`) });
  }
  return out;
}
function skillInstalled(ctx: Ctx, installedName: string): boolean {
  try { return Object.values(readManifest(ctx).planners).some(record => record.files.some(file => SKILL_FILE(installedName).test(file.path))); }
  catch { return false; }
}

function describe(ctx: Ctx, manifest: PluginManifest, state: string): KindInfo {
  const kind = manifest.contributes.canvasCheck!.kind;
  const enabled = ENABLED_STATES.has(state) && plannerToolPlugins(ctx).has(manifest.id);
  return {
    kind: kind.id, title: kind.title, plugin: manifest.id, state, enabled,
    tools: enabled ? (manifest.contributes.mcpTools ?? []).map(tool => pluginMcpName(manifest.id, tool.name)) : [],
    commands: enabled ? (manifest.contributes.commands ?? []).map(command => command.name) : [],
    skills: (manifest.contributes.agentSkill?.skills ?? []).map(skill => ({ name: installedSkillName(manifest.id, skill.name), installed: skillInstalled(ctx, installedSkillName(manifest.id, skill.name)) })),
    ...(kind.startWorkflow ? { startWorkflow: kind.startWorkflow } : {}),
    ...(kind.startVariants ? { startVariants: { ...kind.startVariants } } : {}),
    ...(kind.handoffTool ? { handoffTool: kind.handoffTool } : {}),
  };
}

/** Every kind a plugin offers, on or off. */
export function listKinds(ctx: Ctx): KindInfo[] {
  return pluginRegistry(ctx).canvasKindPlugins(ctx).map(({ manifest, state }) => describe(ctx, manifest, state));
}

function find(ctx: Ctx, kind: string) {
  if (typeof kind !== "string" || !PLUGIN_ID.test(kind)) throw new CoreError("invalid_input", "a kind is 2-64 lowercase letters, digits and hyphens");
  const found = pluginRegistry(ctx).canvasKindPlugins(ctx).filter(entry => entry.manifest.contributes.canvasCheck!.kind.id === kind);
  if (!found.length) throw new CoreError("not_found", `no plugin offers the canvas kind ${kind}`, "pacer canvas kinds lists them");
  // Two plugins of one kind: the first by plugin id answers, as for checks.
  return found[0]!;
}

/** The kind as listed, for a start: the person may start its workflow only while it is on. */
export function kindForStart(ctx: Ctx, kind: string): KindInfo {
  const { manifest, state } = find(ctx, kind);
  return describe(ctx, manifest, state);
}

export interface KindPreview extends KindInfo {
  /** Nothing is changed by a preview. */
  applied: false;
  /** What turning the kind on gives, in the person's words. */
  will: {
    /** Capabilities the plugin is granted. */
    capabilities: string[];
    /** Tools planner sessions will list and commands they will run. */
    tools: string[];
    commands: string[];
    /** The only folders its tools reach: registered canvas project folders and the sources they link. */
    folders: { projects: string[]; linkedSources: string[]; note: string };
    /** Skill files written into connected harnesses, and the harnesses found. */
    harnessFiles: { harness: string; file: string }[];
  };
}

export function previewKind(ctx: Ctx, kind: string): KindPreview {
  const { manifest, state } = find(ctx, kind);
  const info = describe(ctx, manifest, state);
  const projects = listProjects(ctx);
  const linked = projects.map(project => linkedSourcePath(project)).filter((path): path is string => path !== null);
  return {
    ...info, applied: false,
    will: {
      capabilities: manifest.capabilities.map(capability => capability.name),
      tools: (manifest.contributes.mcpTools ?? []).map(tool => pluginMcpName(manifest.id, tool.name)),
      commands: (manifest.contributes.commands ?? []).map(command => command.name),
      folders: {
        projects: projects.map(project => project.root),
        linkedSources: [...new Set(linked)],
        note: "Its tools read and write only inside registered canvas project folders, and read the design system sources they link. An agent working in a worktree reaches only the projects inside it. Its tools can also load pages on this computer's own loopback addresses (127.0.0.1, ::1, localhost) and show their text and pictures to the agent.",
      },
      harnessFiles: (manifest.contributes.agentSkill?.skills ?? []).flatMap(skill => harnessSkillFiles(ctx, installedSkillName(manifest.id, skill.name))),
    },
  };
}

export interface KindChange { kind: KindInfo; skillNotes: string[] }

/** The person's one step. Enabling first, so a first grant (which clears the tool opt-in) comes before the opt-in. */
export async function enableKind(ctx: Ctx, kind: string): Promise<KindChange> {
  const { manifest } = find(ctx, kind);
  const registry = pluginRegistry(ctx);
  const result = await registry.enable(ctx, manifest.id, true);
  await setPlannerTools(ctx, manifest.id, true);
  await publishConfigChange(ctx, "plugins");
  return { kind: listKinds(ctx).find(item => item.plugin === manifest.id)!, skillNotes: result.skillNotes ?? [] };
}

/** Reverses all three: the opt-in first, so a planner never lists tools of a plugin that is stopping, then the plugin and its skills. */
export async function disableKind(ctx: Ctx, kind: string): Promise<KindChange> {
  const { manifest } = find(ctx, kind);
  await setPlannerTools(ctx, manifest.id, false);
  const result = await pluginRegistry(ctx).disable(ctx, manifest.id);
  await publishConfigChange(ctx, "plugins");
  return { kind: listKinds(ctx).find(item => item.plugin === manifest.id)!, skillNotes: result.skillNotes ?? [] };
}
