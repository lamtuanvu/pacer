/** Review: the queue on the left, the selected task's evidence and verdict on the right. */
import { runQuestionAnswer } from "./runs";
import type { AttentionItem } from "../../attention/types";
import { reviewQueue, needsYou } from "../../view-model/selectors";
import { costCopy, reasonCopy } from "../../view-model/copy";
import { displayTitle } from "../../view-model/titles";
import { elapsed } from "../../view-model/time";
import { executorLabel, taskStatus, taskOutcome, attentionStatus, type Status } from "../../view-model/words";
import type { ClientTask } from "../../view-model/snapshot";
import { box, cols, flex, glyph, heading, span, statusSpans, wrap, type Line, lineWidth } from "../frame";
import type { Act, Item } from "../state";
import { blank, defined, empty, GAP, MARK, time, wrapAfter, wrapLines, serviceAct } from "./common";
import { acceptWords, gateStatus, isConflictGate, MERGE_ON_ACCEPT_WORDS, RECORD_ONLY_WORDS } from "../../view-model/run-gate";
import type { Resource, Row, ScreenCtx, ScreenView, TaskDetail } from "./types";
import { managedSkipRows } from "./work";
import {workRows} from "./work";
import { threadActs, threadMessages, threadRows } from "./thread";

export const KINDS = ["boilerplate", "tests", "docs", "rename", "migration", "feature", "debug", "refactor", "performance", "unfamiliar-code", "research"];

/** Review items in scope: oldest first, with a task, not snoozed. */
export function scopedReviewQueue(ctx: Pick<ScreenCtx, "s" | "state">): AttentionItem[] {
  const { s, state } = ctx;
  return reviewQueue(s).filter(a => a.taskId && !(a.snoozedUntil && a.snoozedUntil > s.at) && (state.scope === null || !a.repo || a.repo.key === state.scope));
}

const ACCEPTANCE: Record<string, Status> = {
  passed: { label: "Tests passed", tone: "good", glyph: "✓" },
  failed: { label: "Failed", tone: "bad", glyph: "✕" },
  pending: { label: "Waiting for tests", tone: "neutral", glyph: "…" },
  running: { label: "Testing", tone: "info", glyph: "▶" },
};

/** The answer action for a managed work step waiting on its question (`dispatch.answer`), when it can succeed. */
export function managedAnswerAct(ctx: ScreenCtx, id: string, rev: number | undefined, detail?: TaskDetail): Act | undefined {
  const managedEligible=detail?.workTree?.nodes.find(node=>node.taskId===id)?.retryEligibility?.allowed===true;
  return detail?.work&&managedEligible&&typeof rev==="number"&&detail.state==="needs_input"&&detail.question?.text&&!detail.question.answer&&ctx.supports("dispatch.answer")?{
    label:"Answer work question",effect:{type:"prompt",prompt:{title:detail.question.text,label:"Your answer",required:"Add an answer first.",submit:value=>({type:"action",action:{label:"Answer recorded",op:"dispatch.answer",params:{id,expect_rev:rev,requestId:`tui-answer-${id}-${rev}`,text:value}}})}}
  }:undefined;
}

export function reviewItem(ctx: ScreenCtx, a: AttentionItem, task?: ClientTask, detail?: TaskDetail): Item {
  const id = a.taskId!, title = task ? displayTitle(task) : a.title;
  const userRoot = detail?.work?.userStarted === true && detail.work.parentId === null;
  const rev = typeof task?.rev === "number" ? task.rev : detail?.rev;
  const base = { id, ...(typeof rev === "number" ? { expect_rev: rev } : {}) };
  const verdict = (label: string, verdict: string, extra: Record<string, unknown> = {}) =>
    ({ type: "action" as const, action: { label, op: "task.review", params: { ...base, verdict, ...extra } } });
  if (!ctx.supports("task.review")) return { id: `review:${id}`, actions: [], keys: {} };
  const acceptAllowed = a.kind === "review" && (task ?? detail)?.state === "done" && task?.acceptanceState !== "failed" && detail?.acceptance?.state !== "failed";
  const accept: Act = { label: "Mark accepted", effect: verdict("Accepted", "accept"), confirm: { title: `Accept "${title}"?`, body: [RECORD_ONLY_WORDS], yes: "Accept" } };
  const note = (label: string, verdictName: string, title: string): Act => ({
    label, danger: verdictName === "reject",
    effect: { type: "prompt", prompt: { title, label: "Note for the executor and your planner", required: "Add a note first.", submit: value => verdict(verdictName === "reject" ? "Rejected" : "Sent back", verdictName, { note: value }) } },
  });
  const sendBack = detail&&(!detail.work || userRoot) ? {
    label: "Send back", effect: { type: "prompt" as const, prompt: { title: "Send back with a note", label: "Note for the executor and your planner", required: "Add a note first.",
      submit: (value: string) => ({ ...verdict("Sent back", "send_back", { note: value }),
        ...(userRoot && typeof rev === "number" ? { fallback: [
          { op: "dispatch.review", params: { id, accepted: false, note: value, expect_rev: rev } },
          { op: "dispatch.retry", params: { id, expect_rev: rev, requestId: `sendback-${id}-${rev}`, feedback: value } },
        ] } : {}) }) } },
  } : undefined;
  const reject = note("Reject", "reject", "Reject with a note");
  const options = (detail?.retryOptions ?? []).filter(o => o.state === "ready");
  const retry: Act | undefined = detail&&!detail.work&&options.length ? {
    label: "Retry on another executor",
    effect: { type: "choose", title: "Retry on", options: options.map(o => ({ label: `${executorLabel(o.id)} · ${reasonCopy(o.reason)}`, effect: verdict("Retry requested", "retry", { executor: o.id }) })) },
  } : undefined;
  const managedEligible=detail?.workTree?.nodes.find(node=>node.taskId===id)?.retryEligibility?.allowed===true;
  const managedRetry:Act|undefined=detail?.work&&managedEligible&&typeof rev==="number"&&ctx.supports("dispatch.retry")?{
    label:"Retry work",effect:{type:"action",action:{label:"Retry queued",op:"dispatch.retry",params:{id,expect_rev:rev,requestId:`tui-${id}-${rev}`}}}
  }:undefined;
  const managedAnswer= userRoot && typeof rev === "number" && detail?.state === "needs_input" && detail.question?.text && !detail.question.answer ? {
    label: "Answer", effect: { type: "prompt" as const, prompt: { title: detail.question.text, label: "Your answer", required: "Add an answer first.",
      submit: (value: string) => ({ type: "action" as const, action: { label: "Answer sent", op: "task.answer", params: { id, expect_rev: rev, text: value } },
        fallback: [{ op: "dispatch.answer", params: { id, expect_rev: rev, requestId: `answer-${id}-${rev}`, text: value } }] }) } },
  } : managedAnswerAct(ctx,id,rev,detail);
  const path: Act | undefined = detail?.worktree ? { label: "Show worktree path", effect: { type: "local", label: `Worktree: ${detail.worktree}`, run: () => {} } } : undefined;
  const { reply, answer } = threadActs(ctx, id, detail);
  // A workflow review gate offers what its service item says can be done now.
  if (a.gate) {
    const keys: Item["keys"] = {};
    const actions = defined(a.actions.map((action): Act | undefined => {
      const kind = action.op === "task.review" ? String(action.params.verdict) : action.op;
      const own = serviceAct(ctx, action, title, a);
      if (!own) return undefined;
      const act: Act = kind === "accept"
        ? { label: action.label === "Accept" ? "Accept and merge" : action.label, effect: { type: "action", action: { ...action, label: "Accepted" } }, confirm: { title: `Accept "${title}"?`, body: [action.confirm ?? MERGE_ON_ACCEPT_WORDS], yes: "Accept" } }
        : kind === "send_back" ? { label: action.label, effect: { type: "action", action: { ...action, label: "Sent back" } } }
        : kind === "reject" ? reject
        : own;
      const key = ({ accept: "a", send_back: "s", reject: "r", "run.sync_base": "t" } as Record<string, string>)[kind];
      if (key) keys[key] = act;
      return act;
    }));
    // A review without a conflict still takes the person's own send-back note.
    if (a.gate.kind === "step_review" && sendBack) { actions.splice(1, 0, sendBack); keys.s = sendBack; }
    if (path) keys.o = path;
    if (reply) keys.p = reply;
    return { id: `review:${id}`, actions: defined([...actions, path, reply]), keys };
  }
  return {
    id: `review:${id}`, actions: defined([
      a.kind !== "review" && (task ?? detail)?.state === "done" && task?.acceptanceState !== "failed" && detail?.acceptance?.state !== "failed" ? {...accept,label:"Mark accepted (optional verdict)"} : undefined,
      sendBack, reject, retry, managedAnswer, managedRetry, path, reply, answer]),
    keys: { ...(acceptAllowed ? {a:accept} : {}), ...(sendBack?{s:sendBack}:{}), r: reject, ...(retry ? { t: retry } : {}), ...(managedAnswer?{a:managedAnswer}:{}), ...(managedRetry?{t:managedRetry}:{}), ...(path ? { o: path } : {}), ...(reply ? { p: reply } : {}), ...(answer ? { y: answer } : {}) },
  };
}

export function reviewScreen(ctx: ScreenCtx): ScreenView {
  const {s,theme} = ctx;
  const queue = needsYou(s,{repo:ctx.state.scope});
  const listWidth = ctx.wide ? 52 : ctx.width;
  const list: Row[] = [{line:heading(theme,"Decisions and problems")}];
  const items: Item[] = [];
  for (const a of queue) {
    const task = s.tasks.find(t=>t.id===a.taskId);
    const form = runQuestionAnswer(a, ctx.supports);
    const first = a.actions[0] ? serviceAct(ctx, a.actions[0], a.title, a) : undefined;
    const firstEffect = first?.effect;
    const stopOnly = !form && firstEffect?.type === "action" && firstEffect.action.op === "run.stop";
    const openRun: Act | undefined = a.run && stopOnly
      ? { label: "Open run", effect: { type: "run-view", id: a.run.id } }
      : undefined;
    const acts = defined(a.actions.map(action => serviceAct(ctx, action, a.title, a)));
    const item = a.kind === "review" && a.taskId ? reviewItem(ctx,a,task,ctx.data.details.get(a.taskId)?.value) : {
      id:`attention:${a.id}`,
      primary: form ?? openRun ?? first,
      actions: form || openRun ? acts : defined(a.actions.slice(1).map(action => serviceAct(ctx, action, a.title, a))),
      keys: {},
    };
    items.push(item);
    const w=flex(listWidth-MARK,[{fixed:20},{weight:1,min:8}],1);
    list.push({item:item.id,line:cols([{content:statusSpans(theme,attentionStatus(a,s.tasks)),width:w[0]!},{content:task?displayTitle(task):a.title,width:w[1]!,style:{bold:true}}],1,theme)});
    for(const line of wrap(a.detail,listWidth-MARK,2)) list.push({item:item.id,cont:true,line:[span(line,{fg:"secondary"})]});
    list.push(blank());
  }
  if(!queue.length) list.push(empty("Nothing needs your attention. See Tasks for completed work."));
  const index = items.findIndex(i=>i.id===ctx.state.selected.review);
  const selected = queue[index < 0 ? 0 : index];
  const width = ctx.wide ? ctx.width-listWidth-3 : ctx.width-MARK;
  return {list,items,listWidth,detail:selected?.taskId ? reviewDetail(ctx,selected,ctx.data.details.get(selected.taskId),width)
    : selected ? wrap(selected.detail,width).map(line=>({line:[span(line)]})) : [], needs:selected?.taskId?[selected.taskId]:[]};
}

/** Why a gate item holds a conflict and the commands that resolve it, wrapped at spaces. */
export function conflictRows(a: AttentionItem, width: number): Row[] {
  return [
    ...wrapAfter([], a.detail, width, { fg: "warn" }),
    ...(a.gate?.commands ?? []).flatMap(command => wrapAfter([], `$ ${command}`, width, { fg: "secondary" })),
  ];
}

function loadingRow(ctx: ScreenCtx, text: string): Row {
  return { line: [span(ctx.spinner ? `${ctx.spinner} ${text}` : text, { fg: "muted" })] };
}
export function errorRows(ctx: ScreenCtx, error: NonNullable<Resource<unknown>["error"]>): Row[] {
  return [{ line: statusSpans(ctx.theme, { label: `${error.message}${error.hint ? ` (${error.hint})` : ""}`, tone: "bad", glyph: "✕" }) }, { line: [span("R retries", { fg: "muted" })] }];
}

export function reviewDetail(ctx: ScreenCtx, a: AttentionItem, resource: Resource<TaskDetail> | undefined, width: number): Row[] {
  const { theme, s, now } = ctx, task = s.tasks.find(t => t.id === a.taskId), d = resource?.value;
  const title = task ? displayTitle(task) : d ? displayTitle(d) : a.title;
  const rows: Row[] = [];
  for (const line of wrap(title, width, 2)) rows.push({ line: [span(line, { bold: true })] });
  // What a gate holds up beats "completed", as in the list beside this page; a conflict record asks nothing.
  const shown = d ?? task ?? { state: "done" };
  const status = gateStatus(s.attention, { ...shown, id: a.taskId! }) ?? taskStatus(shown);
  const executor = d?.executor ?? task?.executor ?? a.executor;
  const ran = d?.startedAt && d.endedAt ? `ran ${elapsed(d.endedAt - d.startedAt)}` : task?.attemptStartedAt ? `ran ${elapsed(task.updatedAt - task.attemptStartedAt)}` : "";
  const branch = d?.branch ? `${d.branch}${d.base ? ` ${glyph(theme, "→")} ${d.base}` : ""}` : "";
  const dot = ` ${glyph(theme, "·")} `;
  /** A status, then its facts after a separator, wrapped; no separator when there are no facts. */
  const facts = (status: Line, parts: (string | null | undefined)[], room: number): Line[] => {
    const text = parts.filter(Boolean).join(dot);
    return text ? wrapLines([...status, span(dot, { fg: "secondary" })], text, room, { fg: "secondary" }) : [status];
  };
  rows.push(...facts(statusSpans(theme, status), [executorLabel(executor), ran, branch], width).map(line => ({ line })));
  const finished = d?.endedAt ?? task?.updatedAt;
  rows.push({ line: [span([a.repo?.label ?? task?.repo?.label, finished ? `finished ${time(ctx, finished)}` : ""].filter(Boolean).join(` ${glyph(theme, "·")} `), { fg: "muted" })] });
  // A conflict leads the page: what happened and the commands that resolve it.
  if (isConflictGate(a)) rows.push(blank(), ...conflictRows(a, width));
  if (resource?.loading && !d) return [...rows, blank(), loadingRow(ctx, "Loading task…")];
  if (resource?.error && !d) {
    const removed = /worktree/i.test(resource.error.message) && /removed|missing|not found/i.test(resource.error.message);
    return [...rows, blank(), ...(removed ? [{ line: statusSpans(theme, { label: "Changes unavailable · the worktree was removed after the task finished", tone: "warn", glyph: "!" }) }] : errorRows(ctx, resource.error))];
  }
  if (!d) return [...rows, blank(), loadingRow(ctx, "Loading task…")];
  if (resource?.loading) rows.push({ line: [span("Updating…", { fg: "muted" })] });

  rows.push(blank(), {line:heading(theme,"Result")});
  const summary = d.summary?.trim();
  const concise = summary && summary.split("\n").length <= 8 && !/I'll start|Let me (?:read|look|check|explore)/i.test(summary);
  rows.push(...wrapLines([],concise?summary:"Execution ended. Inspect checks and changes.",width,{}).map(line=>({line})));
  rows.push({line:statusSpans(theme,taskOutcome(d))});
  rows.push(...wrapLines([],d.reviewRequest ? `Review requested: ${d.reviewRequest.note}` : "",width,{}).map(line=>({line})));
  rows.push(...managedSkipRows(d,width));
  rows.push(blank(),{line:heading(theme,"Delivery")},{line:[span("Integration not recorded",{fg:"muted"})]});

  // Done when
  rows.push(blank());
  const acc = d.acceptance ?? (task as { acceptance?: TaskDetail["acceptance"] } | undefined)?.acceptance;
  const doneWhen: Line[] = acc?.cmd
    ? [[span(acc.cmd)], ...facts(statusSpans(theme, ACCEPTANCE[acc.state ?? ""] ?? { label: "No done-when command", tone: "neutral", glyph: "?" }), [acc.summary, acc.durationS != null ? `checks ran ${acc.durationS} s` : "", acc.machine ? `run by pacer on ${acc.machine}` : ""], width - 4)]
    : [[span("No done-when command", { fg: "muted" })]];
  rows.push(...box(theme, "Done when", doneWhen, width).map(line => ({ line })));

  // Why this executor
  const why: Line[] = [...wrapLines([], reasonCopy(d.routing?.why), width - 4, {}), ...(d.routing?.skipped ?? []).slice(0, 3).flatMap(x => wrapLines([], `Skipped ${executorLabel(x.executor)}: ${reasonCopy(x.reason)}`, width - 4, { fg: "secondary" }))];
  if (d.cost?.executor) why.push(...wrapLines([], `Cost: ${costCopy(d.cost.executor ?? null)}`, width - 4, { fg: "secondary" }));
  rows.push(...box(theme, `Why ${executorLabel(executor)}`, why, width).map(line => ({ line })));
  if(d.work)rows.push(blank(),...workRows(ctx,d,width));
  if (ctx.supports("msg.log") && threadMessages(d)) rows.push(...threadRows(ctx, d, threadMessages(d)?.value, width));

  // Changes
  rows.push(blank());
  const files = d.files ?? [];
  const added = files.reduce((n, f) => n + (f.added ?? 0), 0), removed = files.reduce((n, f) => n + (f.removed ?? 0), 0);
  rows.push({ line: heading(theme, "Changes", `${files.length} ${files.length === 1 ? "file" : "files"}`, files.length ? `+${added} −${removed}` : undefined) });
  if (!files.length) rows.push(empty("No changes recorded."));
  const w = flex(width, [{ fixed: 1 }, { weight: 1, min: 10 }, { fixed: 6 }, { fixed: 6 }]);
  for (const f of files.slice(0, 12)) {
    rows.push({ line: cols([
      { content: (f.status[0] ?? "?").toUpperCase(), width: w[0]!, style: { fg: "muted" } },
      { content: f.path, width: w[1]! },
      { content: f.binary ? "binary" : `+${f.added ?? 0}`, width: w[2]!, align: "right", style: { fg: "good" } },
      { content: f.binary ? "" : `−${f.removed ?? 0}`, width: w[3]!, align: "right", style: { fg: "bad" } },
    ], GAP, theme) });
  }
  if (files.length > 12) rows.push(empty(`+${files.length - 12} more files · pacer review ${d.id} shows the diff`));

  // Verdict
  rows.push(blank());
  const can = a.kind === "review" && ctx.supports("task.review") && !d.review && !d.resolved && !d.dismissed && !d.retriedBy;

  // Each verdict key stays whole; groups move to the next line when the box is narrow.
  const available:Partial<Record<"a"|"s"|"r"|"t",Act>>=can?reviewItem(ctx,a,task,d).keys:{};
  // A gate item words its own actions; `t` there tries the base update again.
  const groups: Line[] = (["a","s","r","t"] as const).flatMap(key=>{
    const action=available[key];
    return action?[[span(key,{bold:true}),span(` ${action.label}`,{fg:key==="r"?"bad":key==="a"?"ink":"secondary",bold:key==="a"})]]:[];
  });
  const keyLines: Line[] = [];
  for (const group of groups) {
    const last = keyLines.at(-1);
    if (last && lineWidth(last) + 3 + lineWidth(group) <= width - 4) last.push(span("   "), ...group);
    else keyLines.push([...group]);
  }
  const body: Line[] = can ? keyLines : wrapLines([], `This pacer service does not offer reviews here. Use pacer review ${d.id}.`, width - 4, { fg: "muted" });
  if (a.kind === "review" && !ctx.supports("task.review")) rows.push(empty("This service does not offer reviews here."));
  if (can) rows.push(...box(theme, "Your verdict", [...body, ...wrapLines([], acceptWords(a.gate ? a : undefined), width - 4, { fg: "muted" })], width).map(line => ({ line })));
  void now;
  return rows;
}
