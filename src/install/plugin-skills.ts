// Skills that enabled plugins contribute (`contributes.agentSkill`, protocol 1.13.0): reading each body from the plugin
// bundle, and choosing what the planner installer gets. The installer writes them (plugins/pacer-planners/skill.ts).
import { closeSync, constants, existsSync, fstatSync, lstatSync, openSync, readdirSync, readSync, realpathSync, rmdirSync, rmSync } from "node:fs";
import { dirname, join, sep } from "node:path";
import { z } from "zod";
import { readJson, writeJsonAtomic } from "../fsutil";
import { pluginRegistry } from "../plugins";
import { appendPluginLog } from "../plugins/host";
import { PLUGIN_ID } from "../plugins/tools-protocol";
import type { PluginRegistry } from "../plugins/registry";
import {
  AGENT_SKILL_BODY_MAX_BYTES, PLANNER_SKILLS_MAX, PLANNER_SKILLS_SERIALIZED_MAX_BYTES, agentSkillBodyFits,
  installedSkillName as installedNameOf, plannerSkills, plannerSkillsKeep, PLANNER_SKILLS_KEEP_MAX, type PlannerSkill,
} from "../plugins/protocol";
import type { Ctx } from "../types";
import { readManifest } from "./manifest";
import type { IntegrationResult } from "./reconcile";

export interface PluginSkill { pluginId: string; name: string; description: string; body: string }

/** `<plugin-id>-<name>`, or the plugin id when the skill name equals it. */
export const installedSkillName = (skill: Pick<PluginSkill, "pluginId" | "name">): string => installedNameOf(skill.pluginId, skill.name);
/** That folder is pacer's own skill. */
const RESERVED = "pacer";

/**
 * Read one file of a plugin bundle as text. The path comes from the plugin: it must stay inside the bundle, name a
 * regular file with one link, and be small. Any symlink at the end, a path that resolves outside, a FIFO or device,
 * a file over the skill limit or one that is not text is refused. The file is opened without following links and
 * never blocks on a special file.
 */
export function readBundleFile(dir: string, file: string): string {
  if (!file || file.length > 256 || file.includes("\0") || file.includes("\\") || file.startsWith("/") || file.split("/").some(part => part === "" || part === "." || part === ".."))
    throw new Error("the file path is not a path inside the plugin folder");
  const root = realpathSync(dir), path = join(root, file);
  const resolved = realpathSync(path);
  if (!resolved.startsWith(root + sep)) throw new Error("the file resolves outside the plugin folder");
  const named = lstatSync(path);
  if (named.isSymbolicLink()) throw new Error("the file is a symbolic link");
  const fd = openSync(resolved, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  try {
    const opened = fstatSync(fd);
    if (!opened.isFile()) throw new Error("the file is not a regular file");
    if (opened.nlink !== 1) throw new Error("the file has more than one link");
    if (opened.dev !== named.dev || opened.ino !== named.ino) throw new Error("the file changed while it was read");
    if (opened.size > AGENT_SKILL_BODY_MAX_BYTES) throw new Error(`the file is over ${AGENT_SKILL_BODY_MAX_BYTES} bytes`);
    const buffer = Buffer.alloc(AGENT_SKILL_BODY_MAX_BYTES + 1);
    let length = 0;
    for (;;) {
      const read = readSync(fd, buffer, length, buffer.length - length, null);
      if (read === 0) break;
      length += read;
      if (length > AGENT_SKILL_BODY_MAX_BYTES) throw new Error(`the file is over ${AGENT_SKILL_BODY_MAX_BYTES} bytes`);
    }
    return decode(buffer.subarray(0, length));
  } finally { closeSync(fd); }
}
function decode(bytes: Uint8Array): string {
  let text: string;
  try { text = new TextDecoder("utf-8", { fatal: true }).decode(bytes); }
  catch { throw new Error("the file is not valid UTF-8 text"); }
  if (text.includes("\0")) throw new Error("the file contains a NUL character");
  if (!text.trim()) throw new Error("the file is empty");
  return text;
}

/** What `enabledPluginSkills` found: the skills it read, and one line for each it could not use. */
export interface SkillScan {
  skills: PluginSkill[];
  skipped: string[];
  /** Plugins whose taken text is missing or damaged. Their installed skills are left exactly as they are. */
  held: string[];
  /** The skills (by the plugin's own manifest) of the held plugins: what the installer must leave in place. */
  heldSkills: { pluginId: string; name: string }[];
  /** Things worth saying that are not failures (a plugin changed since its text was taken). */
  notes: string[];
}

// The text of a plugin's skills is taken when the plugin is enabled, like a web bundle (2026-10-31 spec: "later
// changes have no effect until the plugin is enabled again"). A bundled plugin's text is embedded in pacer and needs no
// snapshot. The snapshot is the only source of an installed plugin's skills: the plugin folder is read once, at enable.
const snapshotSkill = z.object({ name: z.string().min(1).max(64), description: z.string().max(1024), body: z.string() }).strict();
const snapshotShape = z.object({ schema: z.literal(1), version: z.string().max(64), skills: z.array(snapshotSkill).max(16), skipped: z.array(z.string().max(1024)).max(16) }).strict();
type SkillSnapshot = z.infer<typeof snapshotShape>;
const snapshotPath = (ctx: Ctx, id: string): string => {
  if (!PLUGIN_ID.test(id)) throw new Error(`not a plugin id: ${JSON.stringify(id.slice(0, 80))}`);
  return join(ctx.pacerHome, "plugin-skills", `${id}.json`);
};
const forgetSnapshot = (ctx: Ctx, id: string): void => rmSync(snapshotPath(ctx, id), { force: true });

type Source = ReturnType<PluginRegistry["agentSkillSources"]>[number];
/** Read the skill files of a non-bundled plugin now, and keep what was read. The folder is not read again until the next enable. */
export function takePluginSkillSnapshot(ctx: Ctx, source: Source): void {
  const skills: SkillSnapshot["skills"] = [], skipped: string[] = [];
  for (const entry of source.skills) {
    try {
      if (!source.dir) throw new Error("the plugin has no folder");
      const body = readBundleFile(source.dir, entry.file);
      if (!agentSkillBodyFits(body)) throw new Error(`the body is over ${AGENT_SKILL_BODY_MAX_BYTES} bytes`);
      skills.push({ name: entry.name, description: entry.description, body });
    } catch (error) {
      skipped.push(`skill ${entry.name} of plugin ${source.id} was not installed: ${error instanceof Error ? error.message : String(error)}`);
    }
  }
  writeJsonAtomic(snapshotPath(ctx, source.id), { schema: 1, version: source.version, skills, skipped } satisfies SkillSnapshot);
}
function readSnapshot(ctx: Ctx, id: string): SkillSnapshot | "missing" | "damaged" {
  const path = snapshotPath(ctx, id);
  if (!existsSync(path)) return "missing";
  const parsed = snapshotShape.safeParse(readJson<unknown>(path));
  return parsed.success ? parsed.data : "damaged";
}

/** Every skill of every enabled plugin, bodies read and bounded. A skill whose file cannot be used is skipped and reported. */
export function scanPluginSkills(ctx: Ctx, registry: PluginRegistry = pluginRegistry(ctx)): SkillScan {
  const skills: PluginSkill[] = [], skipped: string[] = [], held: string[] = [], heldSkills: SkillScan["heldSkills"] = [], notes: string[] = [];
  for (const source of registry.agentSkillSources(ctx)) {
    if (source.bundled) {
      for (const entry of source.skills) {
        const label = `skill ${entry.name} of plugin ${source.id}`;
        try {
          const text = source.files?.[entry.file];
          if (typeof text !== "string") throw new Error("a bundled plugin must embed its skill files");
          if (!agentSkillBodyFits(text)) throw new Error(`the body is over ${AGENT_SKILL_BODY_MAX_BYTES} bytes`);
          if (!text.trim()) throw new Error("the file is empty");
          skills.push({ pluginId: source.id, name: entry.name, description: entry.description, body: text });
        } catch (error) {
          skipped.push(`${label} was not installed: ${error instanceof Error ? error.message : String(error)}`);
        }
      }
      continue;
    }
    const snapshot = readSnapshot(ctx, source.id);
    if (typeof snapshot === "string") {
      held.push(source.id);
      for (const entry of source.skills) heldSkills.push({ pluginId: source.id, name: entry.name });
      skipped.push(`skills of plugin ${source.id} were left as they are: the text taken when it was enabled is ${snapshot}; enable the plugin again`);
      continue;
    }
    for (const entry of snapshot.skills) skills.push({ pluginId: source.id, name: entry.name, description: entry.description, body: entry.body });
    skipped.push(...snapshot.skipped);
    if (snapshot.version !== source.version) notes.push(`plugin ${source.id} is version ${source.version} but its skills were taken from ${snapshot.version}; enable it again to install the new ones`);
  }
  return { skills, skipped, held, heldSkills, notes };
}

/** The skills of enabled plugins, in a fixed order (plugin id, then name). */
export const enabledPluginSkills = (ctx: Ctx): PluginSkill[] => scanPluginSkills(ctx).skills;

/**
 * The list the host sends in `planner.install` env: no two skills with one installed name (the first by plugin id
 * keeps it, the other is reported), none named like pacer's own, at most `PLANNER_SKILLS_MAX`, and within the
 * serialized size cap (the first that does not fit and every one after it are dropped and reported). The list always
 * passes the protocol schema; if it somehow did not, nothing is sent and that is reported.
 */
export function plannerSkillsFor(ctx: Ctx, registry?: PluginRegistry): { skills: PlannerSkill[]; skipped: string[]; held: string[]; keep: string[]; send: boolean; notes: string[] } {
  const scan = scanPluginSkills(ctx, registry), skipped = [...scan.skipped];
  // Held plugins take part in the order like any other, with the names their manifest declares: the first plugin id
  // keeps a name, so a held plugin's name can win a collision (its file stays, the other skill is reported) or lose it
  // (the other skill is written, the held plugin's name is dropped from the keep list and reported).
  type Entry = { pluginId: string; name: string; skill?: PluginSkill };
  const ordered: Entry[] = [...scan.skills.map(skill => ({ pluginId: skill.pluginId, name: skill.name, skill })), ...scan.heldSkills]
    .sort((a, b) => a.pluginId.localeCompare(b.pluginId) || a.name.localeCompare(b.name));
  const owner = new Map<string, Entry>(), kept: PlannerSkill[] = [], keep: string[] = [];
  let full = false;
  for (const entry of ordered) {
    const installedName = installedSkillName(entry), label = `skill ${entry.name} of plugin ${entry.pluginId}`;
    if (installedName === RESERVED) { skipped.push(`${label} was not installed: ${RESERVED} is the name of pacer's own skill`); continue; }
    const first = owner.get(installedName);
    if (first) { skipped.push(`${label} was not installed: it would be installed as ${installedName}, which skill ${first.name} of plugin ${first.pluginId} already has`); continue; }
    owner.set(installedName, entry);
    if (!entry.skill) { keep.push(installedName); continue; }
    const skill = entry.skill;
    if (full) { skipped.push(`${label} was not installed: the skills of enabled plugins are over the size limit`); continue; }
    const next: PlannerSkill = { plugin: skill.pluginId, name: skill.name, installedName, description: skill.description, body: skill.body };
    if (kept.length >= PLANNER_SKILLS_MAX || Buffer.byteLength(JSON.stringify([...kept, next]), "utf8") > PLANNER_SKILLS_SERIALIZED_MAX_BYTES) {
      full = true;
      skipped.push(`${label} was not installed: the skills of enabled plugins are over the ${kept.length >= PLANNER_SKILLS_MAX ? `${PLANNER_SKILLS_MAX} skill` : "size"} limit`);
      continue;
    }
    kept.push(next);
  }
  // More held names than the list can carry: a name left off would be retired as stale, so nothing is sent at all.
  if (keep.length > PLANNER_SKILLS_KEEP_MAX)
    return { skills: [], skipped: [...skipped, `no plugin skills were installed: more than ${PLANNER_SKILLS_KEEP_MAX} skills are held in place, and a skill left off the list would lose its file`], held: scan.held, keep: [], send: false, notes: scan.notes };
  keep.sort();
  const checked = plannerSkills.safeParse(kept), checkedKeep = plannerSkillsKeep.safeParse(keep);
  if (!checked.success || !checkedKeep.success) {
    const issue = (!checked.success ? checked.error : checkedKeep.error!).issues[0]?.message ?? "the list is invalid";
    // Without a valid list nothing is sent for any plugin: the installer then writes and removes nothing.
    return { skills: [], skipped: [...skipped, `no plugin skills were installed: ${issue}`], held: scan.held, keep: [], send: false, notes: scan.notes };
  }
  return { skills: kept, skipped, held: scan.held, keep, send: true, notes: scan.notes };
}

/**
 * A planner must leave the names on the keep list alone. A planner that did not know the field (or ignored it) would
 * stage a write or removal for one: refuse that plan rather than lose a plugin's installed skill.
 */
export function assertKeptSkillsUntouched(files: readonly { path: string; before: string | null; after: string | null }[], keep: readonly string[]): void {
  for (const file of files) {
    const match = /\/skills\/([a-z0-9][a-z0-9-]{1,63})\/SKILL\.md$/.exec(file.path);
    if (match && keep.includes(match[1]!) && file.before !== file.after) throw new Error(`the planner changed a plugin skill that was to be kept: ${file.path}`);
  }
}

/** `<folder>/skills/<name>/SKILL.md` where the folder name is a plugin skill's, never pacer's own. */
export const isPluginSkillFile = (path: string): boolean => /\/skills\/(?!pacer\/)[a-z0-9][a-z0-9-]{1,63}\/SKILL\.md$/.test(path);

/** The folders of the plugin skill files the install records name. */
function recordedSkillFolders(ctx: Ctx): string[] {
  try {
    return [...new Set(Object.values(readManifest(ctx).planners).flatMap(record => record.files.map(file => file.path).filter(isPluginSkillFile)).map(path => dirname(path)))];
  } catch { return []; }
}
/** A skill folder whose file went away is removed when nothing else is in it: a file the person put there keeps it. A link is never followed. */
function dropEmptySkillFolders(folders: readonly string[]): void {
  for (const dir of folders) {
    try {
      if (!lstatSync(dir).isDirectory() || readdirSync(dir).length) continue;
      rmdirSync(dir);
    } catch { /* gone already, or not ours to remove */ }
  }
}

/** What changing a plugin did to the connected harnesses, in words for the person. */
export interface SkillSync { results: IntegrationResult[]; notes: string[] }

/**
 * Bring the connected harnesses in line after a plugin was enabled, disabled, removed or changed: a plugin skill
 * appears or goes away in every harness pacer is connected to, and in no other. It does nothing unless the plugin
 * contributes skills or an install record still names a plugin skill file. The refresh is the automatic one (it
 * cannot run agent commands) and leaves a file the person changed alone. `taking` means the plugin was just enabled:
 * its skill text is taken now. A plugin that is no longer enabled forgets its taken text.
 *
 * The notes are what the person should know: each harness that failed and why, and each plugin skill file kept
 * or left as it is. They are also written to the plugin's log.
 */
export async function syncPluginSkills(ctx: Ctx, pluginId: string, options: { taking?: boolean } = {}): Promise<SkillSync> {
  if (!PLUGIN_ID.test(pluginId)) throw new Error(`not a plugin id: ${JSON.stringify(pluginId.slice(0, 80))}`);
  const notes: string[] = [];
  const registry = pluginRegistry(ctx), source = registry.agentSkillSources(ctx).find(item => item.id === pluginId);
  if (options.taking && source && !source.bundled) {
    try { takePluginSkillSnapshot(ctx, source); }
    catch (error) { notes.push(`the skills of ${pluginId} could not be read: ${error instanceof Error ? error.message : String(error)}`); }
  } else if (!source) forgetSnapshot(ctx, pluginId);
  const contributes = registry.manifestOf(ctx, pluginId)?.contributes.agentSkill !== undefined;
  let recorded = false;
  try { recorded = Object.values(readManifest(ctx).planners).some(record => record.files.some(file => isPluginSkillFile(file.path))); }
  catch (error) {
    // A plugin that adds no skills has nothing to tell the person about an install record that cannot be read.
    if (contributes) throw error;
    appendPluginLog(ctx, pluginId, "skills", `install records could not be read: ${error instanceof Error ? error.message : String(error)}`);
  }
  let results: IntegrationResult[] = [];
  // The folders plugin skills were installed in, to tidy once their files are gone.
  const folders = recorded ? recordedSkillFolders(ctx) : [];
  if (recorded || contributes) {
    const { reconcileIntegrations } = await import("./reconcile");
    results = await reconcileIntegrations(ctx);
    dropEmptySkillFolders(folders);
    for (const result of results) {
      if (result.state === "conflict" || result.state === "failed") notes.push(`${result.target}: plugin skills were not updated: ${result.detail ?? result.state}`);
      for (const note of result.notes ?? []) if (/\/skills\/|plugin skill/i.test(note)) notes.push(`${result.target}: ${note}`);
    }
  }
  // A plugin held in place (its taken text is missing or damaged) is said at every change, so disabling another one
  // is not silent about it.
  try { for (const line of plannerSkillsFor(ctx, registry).skipped) if (line.includes("were left as they are")) notes.push(line); } catch { /* the doctor says it */ }
  for (const note of notes) appendPluginLog(ctx, pluginId, "skills", note);
  // The person is shown at most 16 lines of at most 1024 characters, the same on every door.
  return { results, notes: notes.slice(0, 16).map(note => note.slice(0, 1024)) };
}
