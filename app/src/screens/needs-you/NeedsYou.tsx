import { useState } from "preact/hooks";
import type { AttentionItem } from "../../../../src/attention/types";
import { needsYou, capacity } from "../../../../src/view-model/selectors";
import { agentInfo, markAgent } from "../../../../src/view-model/agents";
import { durationWords, clock } from "../../../../src/view-model/time";
import { ButtonLink, TextAction } from "../../ds/Button";
import { Page } from "../../ds/Page";
import { Pill } from "../../ds/Pill";
import { AgentMark } from "../../ds/AgentMark";
import { Tabs, EmptyState, Card } from "../../ds/Patterns";
import { useActions } from "../../data/action-context";
import { withQuery, type RouteQuery } from "../../router";
import { RepoFilter } from "../RepoFilter";
import { ActionButton } from "../ActionButton";
import { useTaskContext } from "../task-shared";
import { AnswerPanel } from "./AnswerPanel";
import { GateSteps } from "../review/RunGatePanel";
import { attentionStatus } from "../../../../src/view-model/words";
import type { ClientSnapshot } from "../../../../src/view-model/snapshot";
import { PageHead } from "../../shell/slots";

/** True once this attention row has left the snapshot (effect landed). */
export const attentionGone = (item: AttentionItem) => (s: { snapshot: ClientSnapshot | null }) =>
  !s.snapshot?.attention?.some(a => a.id === item.id && a.since === item.since);

export const answerHref = (id: string) => `#/needs-you?answer=${encodeURIComponent(id)}`;
export function attentionDestination(item: AttentionItem): string {
  if (!item.taskId && item.run) return `#/runs/${encodeURIComponent(item.run.id)}`;
  const task = `#/tasks/${encodeURIComponent(item.taskId ?? "")}`;
  return item.kind === "question" ? answerHref(item.taskId!) : `${task}/${item.kind === "review" ? "review" : "failure"}`;
}
const tabs = [{ value: "all", label: "All" }, { value: "question", label: "Questions" }, { value: "failed", label: "Failed" }, { value: "review", label: "To review" }];
export function NeedsYouPage({ query }: { query: RouteQuery }) {
  const { state } = useTaskContext(), runner = useActions();
  const [tab, setTab] = useState("all");
  const snapshot = state.snapshot;
  if (!snapshot) return null;
  const now = Date.now() / 1000;
  // A workflow gate and a run's own item (its questions, a blocked planner, a failed step) are listed
  // even without a task: the item carries what to do, and the run view answers it.
  const items = needsYou(snapshot, { repo: query.repo || null }).filter(item => item.gate || runItem(item) || item.taskId && ["question", "failed", "review"].includes(item.kind));
  const inTab = (item: AttentionItem, value: string) => value === "all" || item.kind === value || value === "failed" && (item.gate?.kind === "adoption" || item.kind === "orchestrator_failed" || item.kind === "publish_hold");
  const shown = items.filter(item => inTab(item, tab));
  // An executor needs attention when it is down, blocked, its reading went historical (the record's freshness), or nothing says it can take work.
  const unavailable = capacity(snapshot).filter(row => row.rank !== "planner" && (["down", "blocked", "exhausted", "disabled", "failing"].includes(row.state)
    || (row.usageState ? row.usageState.freshness === "historical" : !!row.stale)
    || (row.eligibility ? row.eligibility.state !== "eligible" || row.eligibility.budget === "unknown" : (row.usageState ? row.usageState.figure === null : row.usedPct === null) && row.paceReason !== "unmetered")));
  const answer = new URLSearchParams(typeof location === "undefined" ? "" : location.hash.split("?")[1]).get("answer");
  const oldest = items.length ? Math.min(...items.map(item => item.raisedAt)) : null;
  return <><PageHead>
    <header className="ny-header"><div className="ny-heading"><h1>Needs you</h1><span className="ny-cap">{items.length ? `${items.length} ${items.every(item => item.taskId) ? items.length === 1 ? "task is" : "tasks are" : items.length === 1 ? "item is" : "items are"} waiting on you` : "Nothing needs your attention"}{oldest !== null ? ` · the oldest for ${durationWords(now - oldest)}` : ""} · {unavailable.length ? "agents need attention below" : "nothing else is blocked"}</span></div><RepoFilter snapshot={snapshot} query={query} menu /></header>
    <Tabs id="needs-kind" label="Kind" value={tab} options={tabs.map(option => ({ ...option, label: <>{option.label} <span className="ny-cap">{items.filter(item => inTab(item, option.value)).length}</span></> }))} onChange={setTab} />
  </PageHead>
  <Page width="full" className="pc-needs-you pc-needs-board">
    <section className="ny-list" aria-label="Waiting on you" role="tabpanel" id={`needs-kind-${tab}-panel`} aria-labelledby={`needs-kind-${tab}-tab`}>
      {shown.map(item => {
        if (item.gate) return <GateRow key={item.id} item={item} query={query} now={now} />;
        if (runItem(item)) return <RunRow key={item.id} item={item} query={query} now={now} />;
        const task = snapshot.tasks.find(task => task.id === item.taskId), question = item.kind === "question", review = item.kind === "review";
        const agent = markAgent(item.executor ?? task?.executor ?? "codex", item.account), name = agentInfo(agent).name;
        const href = withQuery(attentionDestination(item), query);
        const stop = item.actions.find(action => action.op === "task.stop");
        const repoLabel = item.repo?.label ?? item.repo?.key ?? "Repository unknown";
        const reason = question ? `${name} asks: ${task?.question?.text ?? item.detail}` : item.detail;
        return <div key={item.id} className="ny-item" data-attention-id={item.id}>
          <span aria-hidden="true" className={`ny-glyph ny-glyph--${question ? "warn" : review ? "info" : "bad"}`}>{question ? "◐" : review ? "●" : "✕"}</span>
          <TextAction className="ny-content" href={item.taskId?withQuery(`#/tasks/${encodeURIComponent(item.taskId)}`,query):href}><span className="ny-title-line"><span className="ny-title" title={task?.fullTitle ?? task?.title ?? item.title}>{task?.fullTitle ?? task?.title ?? item.title}</span><Pill tone={question ? "warn" : review ? "info" : "bad"}>{question ? "Question" : review ? "Ready for review" : "Checks failed"}</Pill></span>
            <span className="ny-reason" title={reason}>{reason}</span>
            <span className="ny-meta ny-cap"><AgentMark agent={agent} size={16} labelled={false} /><span className="ny-mono" title={repoLabel}>{repoLabel}</span> · {question ? "asked " : review ? "finished " : ""}{question || review ? `${durationWords(now - item.raisedAt)} ago` : clock(item.raisedAt, now)}</span>
          </TextAction>
          <span className="ny-actions">{question ? <ButtonLink typography="board" size="sm" href={`#/workspace?task=${encodeURIComponent(item.taskId!)}&panel=session&tab=answer`}>Open in workspace</ButtonLink> : review ? <ButtonLink typography="board" size="sm" href={`#/workspace?task=${encodeURIComponent(item.taskId!)}`}>Open workspace</ButtonLink> : stop ? <ActionButton runner={runner} id={`${item.id}:stop`} action={{ ...stop, label: "Stop task" }} /> : null}<ButtonLink typography="board" size="sm" href={href}>{question ? "Answer" : review ? "Review" : "Inspect failures"}</ButtonLink></span>
        </div>;
      })}
      {!shown.length && <EmptyState title="Nothing needs your attention" description="Tasks appear here when they need an answer, a fix or a review." />}
    </section>
    {!!unavailable.length && <Card tone="warn" aria-label="Agents needing attention"><div className="ny-warning"><span className="ny-glyph ny-glyph--warn" aria-hidden="true">◐</span><span className="ny-warning-copy"><b>{unavailable.length} {unavailable.length === 1 ? "agent can't" : "agents can't"} take work</b><span className="ny-cap">{unavailable.map(row => `${agentInfo(markAgent(row.id, row.account)).name}: ${row.reason ?? row.sub}`).join("; ")}. New work skips them until you fix them.</span></span><ButtonLink typography="board" size="sm" href={`#/settings/agents?${new URLSearchParams({ agent: unavailable[0]!.id })}`}>Fix in Agents</ButtonLink></div></Card>}
    <span className="ny-cap ny-footnote">Answering, retrying or accepting here resumes the task where it stopped. Everything you do is recorded in the task's dispatch trace.</span>
    {answer && <AnswerPanel key={answer} id={answer} close={() => { location.hash = withQuery("#/needs-you", query); }} />}
  </Page></>;
}

/** A workflow run's item that belongs to no task. */
const runItem = (item: AttentionItem) => !item.taskId && !!item.run && ["question", "orchestrator_failed", "publish_hold"].includes(item.kind);

/** Meta already names the run: drop a leading "Subject. " from detail (full or clipped with …). */
export function detailWithoutRunSubject(item: AttentionItem): string {
  const detail = item.detail ?? "";
  const title = item.run?.title?.trim();
  if (!title) return detail;
  if (detail.startsWith(`${title}. `)) return detail.slice(title.length + 2);
  const points = Array.from(title);
  if (points.length > 80) {
    const clipped = `${points.slice(0, 80).join("")}…`;
    if (detail.startsWith(`${clipped}. `)) return detail.slice(clipped.length + 2);
  }
  return detail;
}

/** A run item with the actions it offers; the run view answers what a button cannot. */
function RunRow({ item, query, now }: { item: AttentionItem; query: RouteQuery; now: number }) {
  const runner = useActions();
  const status = attentionStatus(item);
  const href = withQuery(attentionDestination(item), query);
  const actions = item.actions.filter(action => action.op !== "ui.open");
  const gone = attentionGone(item);
  return <div className="ny-item" data-attention-id={item.id}>
    <span aria-hidden="true" className={`ny-glyph ny-glyph--${status.tone === "neutral" ? "info" : status.tone}`}>{status.glyph}</span>
    <div className="ny-gate">
      <TextAction href={href}><span className="ny-title-line"><span className="ny-title" title={item.title}>{item.title}</span><Pill tone={status.tone}>{status.label}</Pill></span></TextAction>
      <span className="ny-reason">{detailWithoutRunSubject(item)}</span>
      <span className="ny-meta ny-cap">{item.run!.title} · waiting {durationWords(now - item.raisedAt)}</span>
    </div>
    <span className="ny-actions">
      <ButtonLink typography="board" size="sm" href={href}>{item.question ? "Answer in run" : "Open run"}</ButtonLink>
      {actions.map(action => <ActionButton key={action.label} runner={runner} id={`${item.id}:${action.label}`} item={item} action={action} confirmDone={gone} />)}
    </span>
  </div>;
}

/** A workflow gate in its own words, with the actions its item offers. */
function GateRow({ item, query, now }: { item: AttentionItem; query: RouteQuery; now: number }) {
  const runner = useActions(), review = item.gate!.kind === "step_review" || item.gate!.kind === "step_conflict";
  const status = attentionStatus(item);
  const task = item.taskId ? `#/tasks/${encodeURIComponent(item.taskId)}` : item.run ? `#/runs/${encodeURIComponent(item.run.id)}` : "#/runs";
  const actions = item.actions.filter(action => action.op !== "ui.open");
  const gone = attentionGone(item);
  return <div className="ny-item" data-attention-id={item.id}>
    <span aria-hidden="true" className={`ny-glyph ny-glyph--${status.tone === "neutral" ? "info" : status.tone}`}>{status.glyph}</span>
    <div className="ny-gate">
      <TextAction href={withQuery(task, query)}><span className="ny-title-line"><span className="ny-title" title={item.title}>{item.title}</span><Pill tone={status.tone}>{status.label}</Pill></span></TextAction>
      <span className="ny-reason">{item.detail}</span>
      <GateSteps item={item} />
      <span className="ny-meta ny-cap">{item.run ? `${item.run.title} · ` : ""}waiting {durationWords(now - item.raisedAt)}</span>
    </div>
    <span className="ny-actions">
      {review && <ButtonLink typography="board" size="sm" href={withQuery(`${task}/review`, query)}>Review</ButtonLink>}
      {actions.map(action => <ActionButton key={action.label} runner={runner} id={`${item.id}:${action.label}`} item={item} action={action} confirmDone={gone} />)}
    </span>
  </div>;
}
