import type { Mention } from "../../../../src/assistant/types";
import { executorLabel, executorRowStatus, taskPageStatus, type TaskStatusInput } from "../../../../src/view-model/words";
import { displayTitle } from "../../../../src/view-model/titles";
import { clock } from "../../../../src/view-model/time";

/** Something pacer knows that the next question points at. `id` is what the service looks up: a task id, an account name or a repository key; `label` is pacer's own name for it. */
export interface Pill { kind: "task" | "executor" | "repo"; id: string; label: string }
/** The service takes no more in one question. */
export const MAX_PILLS = 5;
export const PILLS_FULL = "A question can mention five things at most. Remove one to add another.";
/** The most results the mention menu lists. */
export const MAX_RESULTS = 8;

export const pillKey = (p: Pick<Pill, "kind" | "id">): string => `${p.kind}:${p.id}`;
export const toMention = (p: Pill): Mention => p.kind === "repo" ? { kind: "repo", repo: p.id } : { kind: p.kind, id: p.id };

/** Pills read back from storage: anything else is left out, never thrown. */
export function cleanPills(value: unknown): Pill[] {
  if (!Array.isArray(value)) return [];
  return addPills([], value.filter((p): p is Pill => !!p && typeof p === "object" && ["task", "executor", "repo"].includes((p as Pill).kind) && typeof (p as Pill).id === "string" && !!(p as Pill).id && typeof (p as Pill).label === "string").map(({ kind, id, label }) => ({ kind, id, label })));
}
export function parsePills(text: string): Pill[] { try { return cleanPills(JSON.parse(text)); } catch { return []; } }
/** Joins two lists: no item twice, and at most five. */
export function addPills(now: Pill[], more: Pill[]): Pill[] {
  const out = [...now];
  for (const p of more) if (out.length < MAX_PILLS && !out.some(o => pillKey(o) === pillKey(p))) out.push(p);
  return out;
}

/** What the caret is in: a `/command` being the whole message so far, or an `@mention` at the start of a word. */
export interface Token { kind: "command" | "mention"; from: number; to: number; query: string }
export function tokenAt(text: string, caret: number): Token | null {
  const before = text.slice(0, caret), command = /^\/([a-z]*)$/i.exec(before);
  // Only while the message is nothing but the command: "/usr/bin" and "/new things" are ordinary text.
  if (command && !text.slice(caret).trim()) return { kind: "command", from: 0, to: caret, query: command[1]!.toLowerCase() };
  // After a space, an opening bracket or a quote; never inside a word or an email address.
  const mention = /(?:^|[\s([{"'“‘])@([^\s@]*)$/.exec(before);
  if (!mention) return null;
  const from = caret - mention[1]!.length - 1;
  return { kind: "mention", from, to: caret + /^\S*/.exec(text.slice(caret))![0].length, query: mention[1]! };
}
/** The text without the token, and where the caret goes. One of the two spaces around it goes too. */
export function withoutToken(text: string, token: Token): { text: string; caret: number } {
  const before = text.slice(0, token.from), after = text.slice(token.to);
  return { text: before + (/(^|\s)$/.test(before) ? after.replace(/^\s/, "") : after), caret: before.length };
}

/** One of pacer's own commands. `blocked` is why it cannot run now, in words. */
export interface Command { name: string; what: string; blocked: string | null; run: () => void }
export const matchCommands = (commands: Command[], query: string): Command[] => commands.filter(c => c.name.startsWith(query));

export interface MentionRow extends Pill { meta: string; agent?: string }
export interface MentionGroup { title: string; rows: MentionRow[] }
type Executor = { id: string; account: string; agent?: string; state: string; untested?: boolean; recentFailures?: number; lastCheck?: { passed: boolean } | null };

/** One row for each account an agent runs on; its first runner speaks for it. */
export function agentRows(executors: Executor[]): MentionRow[] {
  const rows: MentionRow[] = [];
  for (const e of executors) if (e.account && !rows.some(r => r.id === e.account)) rows.push({ kind: "executor", id: e.account, label: executorLabel(e.id.split("@")[0]), meta: executorRowStatus(e).label, agent: e.id });
  return rows;
}
export type TaskLike = TaskStatusInput & { id: string; title?: string; fullTitle?: string; goal?: string; updatedAt?: number };
export const taskRows = (tasks: TaskLike[], now: number): MentionRow[] => tasks.map(t => ({ kind: "task", id: t.id, label: displayTitle(t) || t.id, meta: [taskPageStatus(t).label, t.updatedAt ? clock(t.updatedAt, now) : null].filter(Boolean).join(" · ") }));

const SHARE = [2, 4, 2];
/** At most eight results in three groups. The service matched the tasks; agents and repositories are matched here. */
export function mentionGroups(query: string, agents: MentionRow[], tasks: MentionRow[], repos: MentionRow[]): MentionGroup[] {
  const q = query.toLowerCase(), hit = (r: MentionRow) => `${r.label} ${r.id}`.toLowerCase().includes(q);
  const all = [agents.filter(hit), tasks, repos.filter(hit)], take = all.map((rows, n) => Math.min(rows.length, SHARE[n]!));
  let spare = MAX_RESULTS - take.reduce((sum, n) => sum + n, 0);
  for (const n of [1, 0, 2]) { const more = Math.min(spare, all[n]!.length - take[n]!); take[n]! += more; spare -= more; }
  return ["Agents", "Tasks", "Repositories"].map((title, n) => ({ title, rows: all[n]!.slice(0, take[n]) })).filter(g => g.rows.length);
}
