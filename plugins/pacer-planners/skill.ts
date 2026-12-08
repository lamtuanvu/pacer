import { join } from "node:path";
import type { PlanSkill } from "@pacer/plugin/install";
import type { PlannerBuilder } from "./types";

export const PACER_SKILL = `---
name: pacer
description: Control Pacer through discoverable CLI operations, inspect subscription budgets, and route, delegate, observe and review work.
---

# pacer

Use the pacer CLI as the primary interface; MCP is an optional adapter.
Executors (PACER_ROLE=executor) may delegate only when Pacer gives them a scoped PACER_WORK_GRANT for the current work attempt. Use \`pacer dispatch child --goal "..." --request-id "stable-key"\` and review each child. Without that grant, complete the assigned task directly.
For a failed or incomplete child, use \`pacer dispatch retry --id CHILD_ID --request-id stable-retry --expect-rev REV\`. For a child question, use \`pacer dispatch answer --id CHILD_ID --request-id stable-answer --expect-rev REV --text "..."\`. Reuse the same request ID if the response is lost. Inspect the current revision in \`pacer dispatch tree --id CHILD_ID --json\`; a grant cannot retry or answer its own task.

1. \`pacer status\` and \`pacer route <kind> --json\`.
2. \`pacer delegate --brief-file <path|-> --json\`.
   To avoid shell quoting, pipe the JSON to \`pacer delegate --brief-file - --json\`.
   Use \`pacer watch <id> --json\` to stream output until settled, \`pacer wait <id> --json\` for completion only,
   or \`pacer tasks <id> --json\` for a snapshot, instead of polling private task files or executor logs.
3. Converse. \`pacer msg inbox --wait\` shows reports and questions from your tasks; after handling them, run \`pacer msg read <message-id>...\` so the next \`--wait\` blocks for new ones. \`pacer msg send <task> "<text>" --wait\` continues the same agent session in the same worktree and returns its reply. Answer a question with \`pacer msg send <task> "<text>" --answer <message-id>\` (or \`pacer answer <task> "<text>"\`).
   Messages may arrive through the Stop and UserPromptSubmit hooks. Answer them, or run \`pacer msg read <message-id>\` after handling them, before ending your turn. Stop blocking releases after repeated reminders; the inbox remains the source of truth.
4. Review the diff and run acceptance. \`pacer review <id> --accept|--reject\`. \`--send-back --note\` continues the same session with your feedback. \`--retry-on <executor>\` starts over on another executor.
5. \`pacer msg log <task>\` shows the conversation. \`pacer msg close <task>\` ends it without a verdict. Configure repository messaging guardrails with \`pacer msg policy --project <repo-path>\`.
   Use \`pacer delegate --no-grant\` when a user-started task must stay unmanaged.

Use \`pacer stop <id> --json\` to cancel and \`pacer dismiss <id...>\` to hide settled cards.
If an executor hits a provider limit, run \`pacer report-limit <provider>\` so routing skips it.
An "exhausted" executor with allow_paid off stays excluded until its reset; \`pacer account set <name> --allow-paid true\` opts into paid overflow (only with the user's consent).

## Other product actions

Discover only what you need: \`pacer api list --prefix runner. --json\` (or \`--search settings\`).
Inspect one input schema: \`pacer api describe runner.settings.save --json\`.
Invoke: \`pacer api call <op> --params-file - --json\`, piping a JSON object; omit params for {}.
Success is {result}; errors are {error:{code,message,hint?}} on stderr with a nonzero exit.
Use \`expect_rev\` from a fresh read when offered; on conflict re-read before deciding.
Supply \`consent\` only for user-authorized actions. Never replay an uncertain mutation blindly.
Use \`strategy.preview\` before saving; show ranking changes and save/switch only as requested.
Talk to running or finished delegated agents with \`pacer msg\`; use \`pacer session io\` only for a live interactive terminal.
Use \`pacer attachment\` for files and \`pacer api list --prefix client.control --json\` for client controls.
Pending jobs/client requests need status checks; pending is not success. Native actions need a connected desktop.
Use \`pacer help\` for stream/file commands. Do not read private task files, credentials or logs.

## Brief fields

JSON object: \`goal\` (required string), \`title\` (optional explicit title, 1–60 characters; stored separately from the goal), \`repo\` (absolute path, defaults to cwd),
\`kind\`, \`difficulty\` (simple|standard|complex), \`model\` (optional exact model pin), \`scope\`, \`acceptance\` (verification command), \`acceptance_timeout_min\` (integer 1–120, default 10;
acceptance deadline in minutes, also \`--acceptance-timeout-min\`; preserved on retry), \`acceptance_pipefail\` (boolean,
default false), \`constraints\`, \`context\`,
\`executor\`, \`timeout_min\` (1–240), \`worktree\` (current/new/auto),
\`worktree_reason\` (one line, max 200 characters).
Command-line flags override file fields. Give a kind tag, difficulty and a concrete acceptance command.
For example: {"goal":"Fix the flaky test","kind":"debug","difficulty":"standard","acceptance":"bun run test"}.
Choose simple for small edits, standard for routine implementation, and complex for difficult reasoning.
Omitting difficulty currently uses standard and returns a difficulty_missing warning.
\`acceptance\` runs exactly as written (\`bash -c\`/\`sh -c\`); pipeline idioms like
\`grep -v ... | (! grep .)\` or \`cmd | grep -q ...\` behave normally. Set
\`acceptance_pipefail: true\`, or write \`set -o pipefail;\` yourself, to also fail on a
non-final pipeline stage. The reported result always includes the exit code and shell
used, plus a hint for a 141 (SIGPIPE) or an instant empty-output failure.

Choose current for uncommitted work, read-only research/review, installed dependencies/build
output, or a small follow-up there. Choose new when another task or the user is editing there,
for parallel tasks on the same repo, or exploratory/risky work. Give a worktree_reason;
omit the choice to let pacer decide (auto).

Strict/emergency: delegate execution and reserve planner budget for decisions/review.
Normal: delegate substantial execution. Relaxed: execute directly or delegate when useful.
Review and verify before reporting completion; the worker's report is evidence to check.
`;
export async function installSkill(
  tx: PlannerBuilder,
  dir: string,
): Promise<void> {
  await tx.edit(
    join(dir, "skills", "pacer", "SKILL.md"),
    () => PACER_SKILL,
    [],
  );
  await installPluginSkills(tx, dir);
}

/** The installed folder name: the host builds it from two plugin id grammar names; check it again before it is a path. */
const SKILL_FOLDER = /^[a-z0-9][a-z0-9-]{1,63}$/;
/** Never a plugin's: that folder is pacer's own skill. */
const RESERVED = "pacer";

/**
 * A plugin skill file in the harness's native form (a skill folder with front matter). Name and description come from
 * a plugin: the name is a checked folder name and the description is one line inside a double-quoted YAML string, so
 * neither can add a key, a line or a second document to the front matter.
 */
export function renderPluginSkill(skill: PlanSkill): string {
  const line = skill.description
    // Controls, line and paragraph separators become one space; a lone surrogate becomes U+FFFD.
    .replace(/[\u0000-\u001f\u007f-\u009f\u2028\u2029]+/g, " ")
    .toWellFormed()
    .trim() || skill.installedName;
  const body = skill.body.replace(/^\uFEFF/, "");
  return `---\nname: ${skill.installedName}\ndescription: ${JSON.stringify(line)}\n---\n\n<!-- Installed by pacer from the plugin ${skill.plugin}. -->\n\n${body}${body.endsWith("\n") ? "" : "\n"}`;
}

/** Where a plugin skill is installed under a harness's skill folder, or null when its name is not a usable folder name. */
export function pluginSkillPaths(dir: string, skill: PlanSkill): string | null {
  const name = skill.installedName;
  return SKILL_FOLDER.test(name) && SKILL_FOLDER.test(skill.plugin) && name !== RESERVED ? join(dir, "skills", name, "SKILL.md") : null;
}

/** The recorded skill files this module wrote under `dir`: `<dir>/skills/<name>/SKILL.md`, never the pacer skill. */
function recordedPluginSkills(tx: PlannerBuilder, dir: string): string[] {
  const root = join(dir, "skills") + "/";
  return tx.record.files
    .map(file => file.path)
    .filter(path => {
      const rest = path.startsWith(root) ? path.slice(root.length).split("/") : [];
      return rest.length === 2 && rest[1] === "SKILL.md" && rest[0] !== RESERVED && SKILL_FOLDER.test(rest[0]!);
    });
}

/**
 * Plugin skills next to the pacer skill. Each is written only where nothing of the person's is: a file that exists
 * and that pacer did not write is kept. A recorded file whose plugin is no longer in the list goes away unless the
 * person edited it. Without a list (`env.skills` absent) nothing is written or removed.
 */
export async function installPluginSkills(tx: PlannerBuilder, dir: string): Promise<void> {
  const skills = tx.env.skills;
  if (!skills) return;
  const wanted = new Set<string>();
  // Names the host holds in place (a plugin whose taken text it cannot read): not written, never retired. Only a
  // well-formed name counts, and pacer's own skill is never one.
  for (const name of tx.env.skillsKeep ?? []) {
    if (SKILL_FOLDER.test(name) && name !== RESERVED) wanted.add(join(dir, "skills", name, "SKILL.md"));
  }
  for (const skill of skills) {
    const path = pluginSkillPaths(dir, skill);
    if (!path || wanted.has(path)) {
      tx.notes.push(`skipped skill ${JSON.stringify(skill.installedName.slice(0, 80))} of plugin ${JSON.stringify(skill.plugin.slice(0, 80))}: not a usable skill name`);
      continue;
    }
    wanted.add(path);
    await tx.createIfAbsent(path, renderPluginSkill(skill));
  }
  for (const path of recordedPluginSkills(tx, dir)) if (!wanted.has(path)) await tx.removeOwned(path);
}
