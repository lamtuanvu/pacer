import { useCallback, useEffect, useRef, useState } from "preact/hooks";
import { agentKey, runnerAgent } from "../../../../src/view-model/agents";
import { assistantCliName, type AssistantCli } from "../../../../src/view-model/copy";
import { clock, clockParts } from "../../../../src/view-model/time";
import type { ConversationView } from "../../../../src/assistant/types";

/** A service before chats had marks sends rows without `account` and `running`. */
export type Chat = Pick<ConversationView, "id"> & Partial<ConversationView>;
export interface Candidate { runners?: { id: string }[]; account: string; backend?: "pacer" | "executor"; available?: boolean; liveTools?: boolean; cli?: AssistantCli; reason?: string; models: { id: string; name: string }[] }
interface Caller { call: <T>(op: string, params: unknown) => Promise<T> }

/** How many chats one read brings; the service sends no more at a time. */
export const CHATS_PAGE = 100;

/**
 * Who answers at a place: an agent CLI under its own mark and name, or pacer's agent under the endpoint account's (a vendor's
 * mark when the account carries its name, else the account's initials). pacer's agent calls the endpoint itself, so a runner
 * set up on the same account, such as OpenCode, is not shown for it.
 */
export const placeAgent = (c: Pick<Candidate, "account" | "backend" | "cli">): { agent: string; name: string } => c.backend === "executor"
  ? { agent: agentKey(c.cli ?? "opencode") ?? "opencode", name: assistantCliName(c.cli ?? "opencode") }
  : { agent: agentKey(c.account) ?? c.account, name: c.account };

/**
 * Who answered a chat last, from the account its row names and, where that is known, the `backend`. Otherwise an account
 * offered both through pacer's agent and through its CLI takes the way the assistant is set to use it now (`current`).
 */
export function answeredBy(account: string, candidates: Candidate[], current?: { account?: string; cli?: string }, executors: { id: string; account: string }[] = [], backend?: "pacer" | "executor" | null): { agent: string; name: string } {
  const rows = candidates.filter(c => c.account === account), way = backend ?? (current?.account === account && current.cli ? "executor" : "pacer");
  const row = rows.find(c => (c.backend ?? "pacer") === way) ?? (backend ? undefined : rows[0]);
  if (row) return placeAgent(row);
  // An account the assistant cannot use now still has its agent, as long as pacer knows it. OpenCode's accounts are also pacer's
  // agent's, so there it is named only when it is known to have answered.
  const runner = backend === "pacer" ? undefined : executors.find(e => e.account === account), agent = runner && runnerAgent(runner.id);
  return { agent: agentKey(agent && (agent !== "opencode" || backend === "executor") ? agent : account) ?? account, name: account };
}

/** "Claude Code · answering now", "localmodel · Yesterday 11:02". */
export function chatLine(chat: Chat, name: string | null, now: number): string {
  return [name, chat.running ? "answering now" : chat.updatedAt ? clock(chat.updatedAt, now) : null].filter(Boolean).join(" · ");
}

/** The full view's groups, newest first, empty ones left out. */
export function chatGroups(chats: Chat[], now: number): { label: string; chats: Chat[] }[] {
  const labels = ["Today", "Earlier this week", "Older"], out = labels.map(label => ({ label, chats: [] as Chat[] }));
  for (const chat of chats) {
    const days = chat.updatedAt ? clockParts(chat.updatedAt, now).days : 0;
    out[days <= 0 ? 0 : days < 7 ? 1 : 2]!.chats.push(chat);
  }
  return out.filter(group => group.chats.length);
}

export interface Chats { rows: Chat[] | null; error: boolean; more: boolean; refresh: () => Promise<Chat[]>; loadMore: () => Promise<void> }

/** The chat list, newest first. A refresh that fails keeps the rows already shown; only the newest read is used. */
export function useChats(api: Caller | undefined): Chats {
  const [rows, setRows] = useState<Chat[] | null>(null), [error, setError] = useState(false), [more, setMore] = useState(false);
  const read = useRef(0), held = useRef<Chat[]>([]), extended = useRef(false);
  const page = useCallback(async (before?: number) => (await api!.call<{ conversations: Chat[] }>("assistant.conversations", { limit: CHATS_PAGE, ...(before === undefined ? {} : { before }) })).conversations, [api]);
  const show = (next: Chat[]) => { held.current = next; setRows(next); setError(false); };
  const refresh = useCallback(async () => {
    if (!api) return [];
    const mine = ++read.current;
    try {
      const first = await page();
      if (read.current !== mine) return first;
      // Older pages already read stay below the first one, without the rows that have moved up into it.
      const ids = new Set(first.map(c => c.id)), last = first[first.length - 1]?.updatedAt;
      const full = first.length === CHATS_PAGE, older = extended.current && full && last !== undefined ? held.current.filter(c => !ids.has(c.id) && (c.updatedAt ?? 0) <= last) : [];
      show([...first, ...older]);
      if (!older.length) { extended.current = false; setMore(full); }
      return first;
    } catch (failed) { if (read.current === mine) setError(true); throw failed; }
  }, [api, page]);
  const loadMore = useCallback(async () => {
    const last = held.current[held.current.length - 1]?.updatedAt;
    if (!api || last === undefined) return;
    const mine = ++read.current;
    try {
      const next = await page(last);
      if (read.current !== mine) return;
      const ids = new Set(held.current.map(c => c.id));
      show([...held.current, ...next.filter(c => !ids.has(c.id))]); extended.current = true; setMore(next.length === CHATS_PAGE);
    } catch { if (read.current === mine) setError(true); }
  }, [api, page]);
  return { rows, error, more, refresh, loadMore };
}

/** Where the assistant can answer, read once a list is shown (its rows draw their marks from it). Null until then. */
export function useCandidates(api: Caller | undefined, wanted: boolean, account: string | undefined): Candidate[] | null {
  const [candidates, setCandidates] = useState<Candidate[] | null>(null);
  useEffect(() => {
    if (!api || !wanted) return;
    let live = true;
    // Without it the list still works; a row then carries its account's name.
    void api.call<{ accounts?: Candidate[] }>("assistant.candidates", {}).then(r => { if (live) setCandidates(r.accounts ?? []); }, () => { if (live) setCandidates(now => now ?? []); });
    return () => { live = false; };
  }, [api, wanted, account]);
  return candidates;
}
