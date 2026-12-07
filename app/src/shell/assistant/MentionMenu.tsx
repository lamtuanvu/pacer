import { useEffect, useState } from "preact/hooks";
import { AgentMark } from "../../ds/AgentMark";
import { SuggestionList } from "../../ds/SuggestionList";
import { markAgent } from "../../../../src/view-model/agents";
import type { Assistant } from "./engine";
import { MAX_PILLS, PILLS_FULL, agentRows, mentionGroups, pillKey, taskRows, type MentionGroup, type MentionRow, type TaskLike } from "./menus";

const DEBOUNCE_MS = 150;
/** The longest text the service searches tasks for. */
const QUERY_MAX = 200;

export interface Mentions { groups: MentionGroup[]; status: string | null; /** More may still come. */ searching?: boolean }

/**
 * What "@query" finds, while `query` is not null: the agents pacer runs, tasks searched on the service (debounced; an
 * answer counts only for the search it was asked for) and the registered repositories. A scope the mention could not be
 * read in is not offered.
 */
export function useMentions(assistant: Assistant, query: string | null): Mentions {
  const { api, scope, mentions, snapshot } = assistant, scoped = scope.kind === "task", repo = scope.kind === "repo" ? scope.repo : null;
  const wanted = query !== null && !scoped && mentions.length < MAX_PILLS, key = wanted ? JSON.stringify([query, repo]) : null;
  const [found, setFound] = useState<{ key: string; tasks: MentionRow[]; failed: boolean } | null>(null);
  const [repos, setRepos] = useState<{ key: string; label: string }[] | "failed" | null>(null);
  useEffect(() => {
    if (key === null || !api) return;
    let live = true;
    const timer = setTimeout(() => {
      const land = (tasks: MentionRow[], failed: boolean) => { if (live) setFound({ key, tasks, failed }); };
      void api.call<{ tasks?: TaskLike[] }>("task.list", { all: true, limit: 8, ...(query ? { q: query.slice(0, QUERY_MAX) } : {}), ...(repo ? { repo } : {}) })
        .then(r => land(taskRows(r.tasks ?? [], Date.now() / 1000), false)).catch(() => land([], true));
    }, DEBOUNCE_MS);
    return () => { live = false; clearTimeout(timer); };
  }, [key, api]);
  // Read each time the menu opens; what was read before is listed meanwhile.
  useEffect(() => {
    if (!wanted || !api) return;
    let live = true;
    void api.call<{ key: string; label: string }[]>("repo.list", {}).then(r => { if (live) setRepos(Array.isArray(r) ? r : []); }, () => { if (live) setRepos(now => Array.isArray(now) ? now : "failed"); });
    return () => { live = false; };
  }, [wanted, api]);
  if (query === null) return { groups: [], status: null };
  if (mentions.length >= MAX_PILLS) return { groups: [], status: PILLS_FULL };
  if (scoped) return { groups: [], status: "This chat looks at one task. Change its context to mention something else." };
  const done = found?.key === key, searching = !done || repos === null, failed = repos === "failed" || (done && found!.failed);
  // The snapshot's label tells two repositories of one name apart.
  const repoRows = (Array.isArray(repos) ? repos : []).filter(r => !repo || r.key === repo).map((r): MentionRow => ({ kind: "repo", id: r.key, label: snapshot?.repos?.find(s => s.key === r.key)?.label ?? r.label, meta: "" }));
  const groups = mentionGroups(query, agentRows(assistant.executors ?? []), done ? found!.tasks : [], repoRows, !searching);
  return { groups, searching, status: searching ? "Searching…" : failed ? "Some results could not be loaded." : groups.length ? null : "Nothing matches." };
}

export function MentionMenu({ id, found, activeId, onActive, onPick }: { id: string; found: Mentions; activeId: string | null; onActive: (id: string) => void; onPick: (id: string) => void }) {
  return <SuggestionList id={id} label="Mentions" activeId={activeId} onActive={onActive} onPick={onPick} status={found.status} note="A mention sends what pacer shows of it, such as a name and a state. It never sends diffs or files."
    groups={found.groups.map(group => ({ title: group.title, options: group.rows.map(row => ({ id: pillKey(row), content: <>
      {row.agent && <AgentMark agent={markAgent(row.agent, row.id)} size={16} labelled={false} />}
      <span className="pc-suggest__name" title={row.label}>{row.label}</span>{row.meta && <span className="pc-suggest__meta">{row.meta}</span>}
    </> })) }))} />;
}
