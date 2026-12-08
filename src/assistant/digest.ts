import type { Redactor } from "./redact";
import { runReadTool, type ReadOp } from "./tools";
import type { AssistantScope, Mention } from "./types";
import type { Ctx } from "../types";

/** At most ~2,000 tokens of host-built summary, so most questions need no tool round. */
export const DIGEST_MAX_CHARS = 8_000;

/** One mention keeps at most 2 KiB; the mentions together at most this many bytes, so the general summary always keeps room. */
export const MENTION_MAX_BYTES = 2048;
export const MENTIONS_TOTAL_BYTES = 6000;
/** A mention that has not been read by now is left out; reading one never holds the turn longer. */
export const MENTION_TIMEOUT_MS = 3000;
const SAFE_ID = /^[A-Za-z0-9][A-Za-z0-9_.:-]{0,127}$/;
/** `<data mention="executor">\n` and `\n</data>` plus the newline before each block. */
const BLOCK_TAGS = 36;
const UNREADABLE = "could not be read";
const escapeMarkup = (text: string) => text.replaceAll("<", "\\u003c");

/** Cut to at most `max` bytes of UTF-8, between characters and never inside a `\uXXXX` escape. */
export function cutBytes(text: string, max: number): string {
  if (Buffer.byteLength(text) <= max) return text;
  return Buffer.from(text).subarray(0, max).toString("utf8").replace(/\uFFFD+$/, "").replace(/\\(u[0-9a-fA-F]{0,3})?$/, "");
}

const clip = (text: string, max: number) => (text.length > max ? `${text.slice(0, max - 1)}…` : text);

/** A repository path can be 4,096 characters; the line names it by its first characters so the mentions keep their room. */
const SCOPE_NAME_MAX = 200;
const scopeLine = (scope: AssistantScope) =>
  `Scope: ${scope.kind === "dispatch" ? `dispatch, last ${scope.days} days` : scope.kind === "task" ? `task ${clip(scope.id, SCOPE_NAME_MAX).toWellFormed()}` : `repository ${clip(scope.repo, SCOPE_NAME_MAX).toWellFormed()}`}.`;

/** The chosen account's row of the `budget` tool, in plain words. Never a live reading. */
function budgetLine(content: string, account: string | null): string {
  let view: { accounts?: { name?: string; verdict?: string; usedPct?: number | null; pacePct?: number | null; resetsAt?: string | number | null; window?: string | null; stale?: boolean }[] };
  try { view = JSON.parse(content) as typeof view; } catch { return "not readable."; }
  const row = account ? view.accounts?.find(a => a.name === account) : undefined;
  if (!row) return `${account ?? "The chosen account"} has no cached reading.`;
  const facts = [
    row.verdict && `verdict ${row.verdict}`,
    typeof row.usedPct === "number" && `used ${row.usedPct}%`,
    typeof row.pacePct === "number" && `pace ${row.pacePct}%`,
    row.window && `window ${row.window}`,
    row.resetsAt != null && `resets ${row.resetsAt}`,
    row.stale && "stale",
  ].filter((fact): fact is string => !!fact);
  return facts.length ? `${account}: ${facts.join(", ")}.` : `${account}: no cached reading.`;
}

interface MentionOpts { read: ReadOp; scope: AssistantScope; redactor: Redactor; knownRepos: (ctx: Ctx) => string[] }
type Json = Record<string, unknown>;

/** The data of one mention, as JSON text, or null when it cannot be read in this scope. Everything goes through the assistant's own read tools. */
async function mentionBody(ctx: Ctx, m: Mention, o: MentionOpts): Promise<string | null> {
  const run = async (tool: string, args: Json) => {
    const out = await runReadTool(ctx, tool, args, o);
    if (!out.ok) return null;
    const view = JSON.parse(out.content) as Json;
    return view.empty ? null : view;
  };
  if (m.kind === "task") {
    if (!SAFE_ID.test(m.id)) return null;
    const view = await run("task_get", { id: m.id });
    const node = view && ((view.nodes as Json[] | undefined)?.find(n => n.taskId === m.id || n.id === m.id) ?? view);
    if (!node || (node.title === undefined && node.state === undefined)) return null;
    // Only these fields: the title and state the tools already show, never the goal, context or decisions.
    return JSON.stringify({ id: m.id, title: node.title, state: node.state, ...(node.executor !== undefined ? { executor: node.executor } : {}) });
  }
  if (m.kind === "executor") {
    const view = await run("budget", {});
    const known = (view?.accounts as { name?: string }[] | undefined)?.some(a => a.name === m.id);
    return known ? JSON.stringify({ id: m.id, usage: budgetLine(JSON.stringify(view), m.id) }) : null;
  }
  // A repository must be a registered one, and inside a repository scope only that one.
  if (o.scope.kind === "repo" && o.scope.repo !== m.repo) return null;
  if (!o.knownRepos(ctx).includes(m.repo) && !(o.scope.kind === "repo" && o.scope.repo === m.repo)) return null;
  const view = await run("tasks_list", { repo: m.repo, limit: 20 });
  return view ? `{"repo":${JSON.stringify(m.repo)},"work":${JSON.stringify(view)}}` : null;
}

async function mentionBlock(ctx: Ctx, m: Mention, o: MentionOpts & { timeoutMs: number }, cap: number): Promise<string> {
  let body: string | null = null;
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    body = await Promise.race([mentionBody(ctx, m, o), new Promise<null>(resolve => { timer = setTimeout(() => resolve(null), o.timeoutMs); })]);
  } catch { body = null; }
  finally { clearTimeout(timer); }
  const subject = m.kind === "repo" ? m.repo : m.id;
  // Redact first, then escape `<` so the data cannot close its block, then cut: a secret is never cut below the redactor's match.
  const text = body ?? JSON.stringify({ kind: m.kind, [m.kind === "repo" ? "repo" : "id"]: subject, error: UNREADABLE });
  return `<data mention="${m.kind}">\n${cutBytes(escapeMarkup(o.redactor.text(text)), cap)}\n</data>`;
}

/**
 * The `digest` of `assistant.reply`: the host's own summary of the turn's context, built through
 * the same read pipeline as the tools (permitted op, projection, redaction, size cap), so it can
 * never carry a key or free text the tools would drop. A read that fails leaves that part out;
 * the digest never fails the turn.
 */
export async function buildDigest(ctx: Ctx, o: { read: ReadOp; scope: AssistantScope; redactor: Redactor; account: string | null; mentions?: Mention[]; knownRepos?: (ctx: Ctx) => string[]; timeoutMs?: number }): Promise<string> {
  const head = [scopeLine(o.scope)];
  const mentions = o.mentions ?? [];
  if (mentions.length) {
    // The room is what the cap leaves after the scope line and each block's own tags, so the digest fits by construction.
    const room = Math.min(MENTIONS_TOTAL_BYTES, DIGEST_MAX_CHARS - head[0]!.length - "\nMentioned:".length - mentions.length * BLOCK_TAGS);
    const cap = Math.max(0, Math.min(MENTION_MAX_BYTES, Math.floor(room / mentions.length)));
    const blocks = await Promise.all(mentions.map(m => mentionBlock(ctx, m, { ...o, knownRepos: o.knownRepos ?? (() => []), timeoutMs: o.timeoutMs ?? MENTION_TIMEOUT_MS }, cap)));
    head.push("Mentioned:", ...blocks);
  }
  const parts: string[] = [];
  for (const [label, tool] of [["Snapshot", "snapshot"], ["Budget", "budget"]] as const) {
    try {
      const out = await runReadTool(ctx, tool, {}, o);
      if (!out.ok) { parts.push(`${label}: unavailable.`); continue; }
      parts.push(label === "Budget" ? `Budget: ${budgetLine(out.content, o.account)}` : `${label}: ${out.content}`);
    } catch { parts.push(`${label}: unavailable.`); }
  }
  // The mentions come first and keep their room; the general summary shrinks to what is left.
  const used = head.join("\n").length;
  const rest = parts.length && DIGEST_MAX_CHARS - used - 1 > 0 ? `\n${clip(parts.join("\n"), DIGEST_MAX_CHARS - used - 1)}` : "";
  return `${head.join("\n")}${rest}`;
}

/**
 * The digest's `Mentioned:` blocks alone, or "". They are already redacted, escaped and capped with the digest. A CLI that
 * resumes a session may keep the system text it first saw, so a resumed turn also sends these in its user message.
 */
export function mentionedBlocks(digest: string): string {
  return /^Mentioned:\n(?:<data mention="[a-z]+">\n[\s\S]*?\n<\/data>\n?)+/m.exec(digest)?.[0].trimEnd() ?? "";
}
