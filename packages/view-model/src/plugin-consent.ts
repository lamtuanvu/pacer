/** What enabling a plugin lets agents do, for the CLI's and the app's prompts (plugin capabilities spec, Permissions). */
export const AGENT_CALLABLE_PROMPT = "Add commands and tools that agents can call. When an agent calls one, it can work inside that agent's task folder.";
/** A skill is text agents are told to follow, written into the harnesses the person has connected to pacer. */
export const AGENT_SKILLS_PROMPT = "Add skills to the agents you have connected to pacer. A skill is text those agents follow; pacer removes it when you disable the plugin.";

/** A check plugin reads the boards and shared files of canvas projects of its kind, and what it finds is shown to agents. */
export const CANVAS_CHECK_PROMPT = "Check the boards of canvas projects of the kinds below, reading their board files and shared files. A board with a blocking finding cannot be marked ready until you override it, and what the plugin finds is shown to your agents.";

/** The prompt with the names, or null for a plugin that adds none of these. */
export function agentCallableConsent({ mcpTools = [], commands = [], agentSkills = [], canvasChecks = [] }: { mcpTools?: string[]; commands?: string[]; agentSkills?: string[]; canvasChecks?: string[] }): string | null {
  const list = (label: string, names: string[]) => names.length ? ` ${label}: ${names.join(", ")}.` : "";
  const callable = mcpTools.length || commands.length ? `${AGENT_CALLABLE_PROMPT}${list("Tools", mcpTools)}${list("Commands", commands)}` : "";
  const skills = agentSkills.length ? `${AGENT_SKILLS_PROMPT}${list("Skills", agentSkills)}` : "";
  const checks = canvasChecks.length ? `${CANVAS_CHECK_PROMPT}${list("Canvas kinds", canvasChecks)}` : "";
  return [callable, skills, checks].filter(Boolean).join(" ") || null;
}
