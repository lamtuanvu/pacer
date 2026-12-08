import { z } from "zod";
import { MCP_TOOL_DESCRIPTION_MAX, PLUGIN_CONTRIBUTION_MAX, PLUGIN_ID, pluginDescription, pluginName, type ContributionIssue } from "./tools-protocol";

/** At most this many skills in one `contributes.agentSkill`. */
export const AGENT_SKILLS_MAX = 4;
/**
 * A skill body is at most 32 KiB. The manifest holds only the file path, so whoever reads the body (the host when it
 * collects skills for the installer) checks it with `agentSkillBodyFits` before it goes into `planner.install`.
 */
export const AGENT_SKILL_BODY_MAX_BYTES = 32 * 1024;
export const AGENT_SKILL_DESCRIPTION_MAX = MCP_TOOL_DESCRIPTION_MAX;
/** Skills the host passes in one `planner.install` call, across all plugins. */
export const PLANNER_SKILLS_MAX = 16;
/**
 * `env.skills` of one `planner.install` call, serialized (JSON-escaped): well under the 1 MiB line, so the call
 * is never dropped. Bodies that fit one by one (32 KiB each) may not fit together; the host decides which go in.
 */
export const PLANNER_SKILLS_SERIALIZED_MAX_BYTES = 512 * 1024;
/** The installed skill name stays within 64 characters (folder and rule names in the harnesses). */
export const INSTALLED_SKILL_NAME_MAX = 64;

export const agentSkillBodyFits = (body: string) => Buffer.byteLength(body, "utf8") <= AGENT_SKILL_BODY_MAX_BYTES;
const skillBody = z.string().max(AGENT_SKILL_BODY_MAX_BYTES).refine(agentSkillBodyFits, `at most ${AGENT_SKILL_BODY_MAX_BYTES} bytes`);

/** `<plugin-id>-<name>`, or the plugin id when the skill name equals it. */
export const installedSkillName = (pluginId: string, name: string) => (name === pluginId ? pluginId : `${pluginId}-${name}`);

/** Control characters (C0, DEL, C1) and the bidirectional marks and overrides: a path with one can rewrite a line printed to a terminal. */
const CONTROL_OR_BIDI = /[\u0000-\u001f\u007f-\u009f\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]/;
const bundlePath = z.string().min(1).max(256).refine(
  file => !CONTROL_OR_BIDI.test(file) && !file.includes("\\") && !file.startsWith("/") && !file.split("/").some(part => part === "" || part === "." || part === ".."),
  "file is a path inside the plugin bundle: no control or bidirectional character, no leading slash, backslash, empty, `.` or `..` segment",
);

export const agentSkillEntry = z.object({
  name: pluginName,
  description: pluginDescription,
  /** Path of the skill body inside the plugin bundle. */
  file: bundlePath,
}).strict();
export const agentSkillContribution = z.object({ skills: z.array(agentSkillEntry).min(1).max(AGENT_SKILLS_MAX) }).strict();
export type AgentSkillContribution = z.infer<typeof agentSkillContribution>;

/** One skill the host hands to the planner installer in `planner.install` env: the body is already read and bounded. */
export const plannerSkill = z.object({
  plugin: z.string().regex(PLUGIN_ID),
  name: pluginName,
  installedName: z.string().min(2).max(INSTALLED_SKILL_NAME_MAX).regex(/^[a-z0-9][a-z0-9-]*$/),
  description: pluginDescription,
  body: skillBody,
}).strict();
export type PlannerSkill = z.infer<typeof plannerSkill>;

/**
 * `env.skills`: each `installedName` is `installedSkillName(plugin, name)` and unique in the list. Two plugins can
 * collide (`foo-bar` + `baz` and `foo` + `bar-baz` both give `foo-bar-baz`); the whole list is refused then, so the
 * host keeps the first skill by plugin id, reports the other and sends a list without the collision.
 */
export const plannerSkills = z.array(plannerSkill).max(PLANNER_SKILLS_MAX).superRefine((skills, ctx) => {
  const owner = new Map<string, number>();
  skills.forEach((skill, index) => {
    const expected = installedSkillName(skill.plugin, skill.name);
    if (skill.installedName !== expected) ctx.addIssue({ code: "custom", path: [index, "installedName"], message: `installedName is installedSkillName(plugin, name): ${expected}` });
    const first = owner.get(skill.installedName);
    if (first !== undefined) ctx.addIssue({ code: "custom", path: [index, "installedName"], message: `installedName ${skill.installedName} collides with skill ${first}: two skills would write one file` });
    else owner.set(skill.installedName, index);
  });
  if (Buffer.byteLength(JSON.stringify(skills), "utf8") > PLANNER_SKILLS_SERIALIZED_MAX_BYTES)
    ctx.addIssue({ code: "custom", message: `the serialized skills are at most ${PLANNER_SKILLS_SERIALIZED_MAX_BYTES} bytes` });
});

/** Installed names the host asks the installer to leave alone in one `planner.install` (a held plugin's, up to 4 skills each). */
export const PLANNER_SKILLS_KEEP_MAX = 64;
/**
 * `env.skillsKeep`: installed names (`<plugin>-<name>`, never `pacer`, unique) the installer neither writes nor
 * removes. It protects a plugin whose taken text the host cannot read; the host derives every name from that plugin's
 * own manifest, so a plugin cannot protect another's files, and it adds none that is also in `env.skills`.
 */
export const plannerSkillsKeep = z.array(z.string().min(2).max(INSTALLED_SKILL_NAME_MAX).regex(/^[a-z0-9][a-z0-9-]{1,63}$/)
  .refine(name => name !== "pacer", "pacer is the name of pacer's own skill")).max(PLANNER_SKILLS_KEEP_MAX)
  .refine(names => new Set(names).size === names.length, "names are unique");

export function agentSkillIssues(pluginId: string, contribution: AgentSkillContribution): ContributionIssue[] {
  const issues: ContributionIssue[] = [];
  const seen = new Set<string>();
  contribution.skills.forEach((skill, index) => {
    const base = ["contributes", "agentSkill", "skills", index];
    if (seen.has(skill.name)) issues.push({ path: [...base, "name"], message: `duplicate skill name ${skill.name}` });
    seen.add(skill.name);
    if (installedSkillName(pluginId, skill.name).length > INSTALLED_SKILL_NAME_MAX)
      issues.push({ path: [...base, "name"], message: `the installed skill name ${installedSkillName(pluginId, skill.name)} is over ${INSTALLED_SKILL_NAME_MAX} characters` });
  });
  return issues;
}
