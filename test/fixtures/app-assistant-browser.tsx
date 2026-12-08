import { render } from "preact";
import { useEffect, useState } from "preact/hooks";
import fixture from "./ui/snapshot.json";
import { Layout } from "../../app/src/shell/Layout";
import { TaskContext } from "../../app/src/screens/task-shared";
import { NavigationProvider } from "../../app/src/navigation";
import { initialState } from "../../app/src/data/store";
import { resolveRoute, type Route } from "../../app/src/router";
import { attachKeyRegistry } from "../../app/src/keys/registry";
import { keys } from "../../app/src/keys/instance";
import { AssistantSlot } from "../../app/src/screens/assistant/AssistantSlot";
import { Page, PageBody, Section } from "../../app/src/ds/Page";
import { Button } from "../../app/src/ds/Button";
import { Prose } from "../../app/src/ds/Prose";
import { assistantEntry } from "../../app/src/shell/assistant-entry";
import { options } from "preact";
import { ApiError } from "../../app/src/data/api";
import { workspaceKey } from "../../app/src/workspace/manager";
import { useViewPosition } from "../../app/src/workspace/activation";
import { followLimits } from "../../app/src/shell/assistant/follow";

// Browser fixture for the assistant sheet: the real Layout and lazy host, with a stub service and a stub per-turn stream.
const w = window as any;
w.refreshes = [] as any[]; w.refreshed = false;
w.settingsCalls = []; w.asked = [] as any[]; w.recorded = [] as any[]; w.selftestCalls = [] as any[];
w.assistantStatus = { available: !location.search.includes("unconfigured"), configured: !location.search.includes("unconfigured"), account: "localmodel", limits: {}, today: { turns: 0, input: 0, output: 0 }, retention: { days: 30 } };
w.assistantSettings = { rev: 4, backend: "pacer", account: null };
const mode = (name: string) => location.search.includes(name);
// `?places`: a service that says where a chat runs. It answers on `oc` (OpenCode); the Claude chat is elsewhere.
const places = location.search.includes("places");
const caps = (liveTools: boolean, resume: boolean, models: string) => ({ liveTools, resume, contextUsage: false, models });
if (places) {
  w.assistantStatus = { ...w.assistantStatus, account: "oc", backend: "executor", cli: "opencode" };
  w.assistantSettings = { rev: 4, backend: "executor", account: "oc", runner: null, model: null };
}
w.slot = null; w.summarised = {} as Record<string, boolean>; w.summaries = [] as any[]; w.summaryResults = [] as any[];
const withExecutors = location.search.includes("executors") || location.search.includes("chats");
const card = { id: "card-1", op: "dispatch.retry", params: { id: "t-20261028-101010-ab12", expect_rev: 3 }, title: "Retry task", summary: "Retry “ota: stale plan” as a new attempt in the same worktree when it still exists, on the executor pacer routes it to.", editable: [{ name: "feedback", label: "Feedback for the new attempt", value: "" }], why: mode("longwhy") ? "It failed on a removed worktree. ".repeat(30) : "It failed on a removed worktree.", state: "pending" };
const card2 = { ...card, id: "card-2", op: "dispatch.stop", params: { id: "t-20261028-101010-cd34", expect_rev: 1 }, title: "Stop task", summary: "Stop “ota: stale plan” and free its worktree.", editable: [], why: "" };
// What the host draws for a card when it knows the task (`?facts`).
const drawn = { question: "Retry Fix updater banner?", subject: "Fix updater banner", facts: [{ label: "Task", value: "Fix updater banner · Failed" }, { label: "Changes", value: "Starts a new attempt in the same worktree when it still exists." }] };
const tool = (turnId: string, seq: number, o: Record<string, unknown> = {}) => ({ id: `${turnId}:t${seq}`, turnId, seq, rev: 1, kind: "tool", name: "snapshot.get", category: "read", verb: "Read", target: "3 tasks that need you", state: "done", ms: 600, output: "Fix updater banner  failed twice", truncated: false, ...o });
const journal = (id: string, question: string, answer: string | null, tools: unknown[] = []) => [
  { id: `${id}:q`, turnId: id, seq: 1, rev: 1, kind: "question", text: question }, ...tools,
  ...(answer ? [{ id: `${id}:a`, turnId: id, seq: 90, rev: 1, kind: "answer", text: answer, state: "done" }] : []),
];
const bigOutput = Array.from({ length: 40 }, (_, n) => `line ${n}: Fix updater banner failed twice on a removed worktree`).join("\n").slice(0, 2048);
const finishedTools = (id: string) => mode("bigtool") ? [tool(id, 2, { output: bigOutput, truncated: true })] : mode("tools") ? [tool(id, 2), tool(id, 3, { verb: "Checked", target: "Claude weekly usage", category: "usage", ms: 200, output: "21% used" })] : mode("drop") ? [tool(id, 2)] : [];
/** `?burst`: one long answer, sent whole on the stream and stored as the turn's answer. */
const BURST = Array.from({ length: mode("flood") ? 200 : 24 }, (_, n) => `Sentence ${n + 1} of the answer.`).join(" ");
const turn = (text: string, id = "turn-1") => {
  const settled = w.turnStates?.[id] ?? "done";
  const full = mode("burst") || mode("flood") || mode("reset") ? BURST : /retry/i.test(text) ? "I suggest a retry." : "Three tasks need you.\n- t-20261028-101010-ab12 failed";
  const answer = settled === "cancelled" ? null : full;
  return { id, conversationId: w.convOf?.[id] ?? "conv-1", at: 1, question: text, answer, state: settled, error: null, account: places ? w.assistantStatus.account : "localmodel", usage: null, cards: /retry/i.test(text) ? (mode("two") ? [card, card2] : [mode("facts") ? { ...card, ...drawn } : card]) : [], citations: [{ label: "t-20261028-101010-ab12", href: "#/tasks/t-20261028-101010-ab12" }], scope: { kind: "dispatch", days: 7 }, items: settled === "cancelled" ? [...journal(id, text, null), { id: `${id}:a`, turnId: id, seq: 90, rev: 1, kind: "answer", text: "", state: "cancelled" }] : journal(id, text, answer, finishedTools(id)) };
};
const running = (id: string, question: string) => ({ ...turn(question, id), answer: null, state: "running", cards: [], citations: [], items: journal(id, question, null) });
const finished = new Set<string>();
w.streams = [] as string[]; w.aborted = [] as string[]; w.cancelled = [] as string[]; w.proseRenders = {} as Record<string, number>;
w.assistantEntry = assistantEntry;
// Counts renders of each Prose by its first words, to show that earlier turns are not re-rendered.
const diffed = options.diffed;
options.diffed = vnode => { if (vnode.type === Prose) { const key = String((vnode.props as any).text).slice(0, 12); w.proseRenders[key] = (w.proseRenders[key] ?? 0) + 1; } diffed?.(vnode); };
let last = "";
// `?hold`: turns stay running until the page calls `finishTurn`, and the service refuses a question while one runs, as it does.
w.convOf = {} as Record<string, string>; w.texts = {} as Record<string, string>; w.turnStates = {} as Record<string, string>; w.askCount = 0; w.askIds = {} as Record<string, any>; w.askAttempts = [] as any[]; w.failNextAsk = null as string | null;
const controllers = new Map<string, { send: (f: unknown) => void; close: () => void }>();
w.finishTurn = (id: string, state = "done") => { w.turnStates[id] = state; finished.add(id); const c = controllers.get(id); if (c) { c.send({ done: { state } }); c.close(); controllers.delete(id); } };
const runningIds = () => [...Object.keys(w.texts), "turn-run"].filter(id => !finished.has(id) && (id !== "turn-run" || mode("running")));
// `?chats`: several chats kept by the stub service, each with its own turns. Used with `?hold`.
const at = Math.floor(Date.now() / 1000);
const past = (conv: string, n: number, text: string, answer: string, extra: Record<string, unknown> = {}) => { const id = `turn-${conv}-${n}`; return { ...turn(text, id), conversationId: conv, answer, items: journal(id, text, answer), cards: [], citations: [], ...extra }; };
w.chats = [
  { id: "conv-a", title: "What needs me today", updatedAt: at - 30, turns: 1, account: "oc" },
  { id: "conv-b", title: "Why reviews pile up on Mondays and what would spread them out across the rest of the working week", updatedAt: at - 60, turns: 1, account: "claude-digest" },
  { id: "conv-c", title: "Retry the failed updater", updatedAt: at - 12 * 86400, turns: 1, account: "gone-account" },
] as any[];
w.book = {
  "conv-a": [past("conv-a", 1, "What needs me today?", "Nothing needs you.")],
  "conv-b": [past("conv-b", 1, "Why do reviews pile up?", "Most tasks finish on Sunday.")],
  "conv-c": [past("conv-c", 1, "Retry the updater", "I suggest a retry.", { cards: mode("two") ? [{ ...card }, { ...card2 }] : [{ ...card }] })],
} as Record<string, any[]>;
if (places) { w.chats = w.chats.slice(0, 2); w.chats[0].backend = "executor"; w.chats[1].backend = "executor"; }
// `?unrecorded`: chats from before a chat's backend was recorded. `?both`: the account of the first answers both ways.
if (mode("unrecorded")) for (const chat of w.chats) chat.backend = null;
// `?menus`: what "@" finds. `taskDelay` slows one search; `failTasks` fails them all. `contexts` is each chat's context figure, `sendFrame` a live one.
w.contexts = {} as Record<string, any>; w.taskCalls = [] as any[]; w.taskDelay = {} as Record<string, number>; w.repoCalls = 0;
w.sendFrame = (id: string, frame: unknown) => controllers.get(id)!.send(frame);
const menuTasks = w.menuTasks = [
  { id: "t-1", title: "Fix updater banner", state: "failed", updatedAt: at - 60 }, { id: "t-2", title: "Update the CLI check", state: "done", updatedAt: at - 120 },
  ...Array.from({ length: 12 }, (_, n) => ({ id: `t-1${n}`, title: `Chore ${n}`, state: "done", updatedAt: at - 1000 - n })),
];
w.calls = [] as { op: string; params: any }[];
const asked = (conv: string) => Object.keys(w.texts).filter(id => w.convOf[id] === conv).map(id => finished.has(id) ? turn(w.texts[id], id) : running(id, w.texts[id]));
async function chatCall(op: string, params: any): Promise<any> {
  w.calls.push({ op, params });
  if (op === "assistant.conversations") {
    if (w.listDelay) await new Promise(r => setTimeout(r, w.listDelay));
    if (w.failList) throw new ApiError("unavailable", "down");
    for (const id of Object.values(w.convOf) as string[]) if (!w.chats.some((c: any) => c.id === id)) w.chats.push({ id, title: w.texts[Object.keys(w.convOf).find(t => w.convOf[t] === id)!], updatedAt: at + 10, turns: 1, account: places ? w.assistantStatus.account : "localmodel", ...(places ? { backend: w.assistantStatus.backend } : {}) });
    const rows = w.chats.map((c: any) => ({ ...c, running: asked(c.id).some(t => t.state === "running") })).sort((x: any, y: any) => y.updatedAt - x.updatedAt);
    return { conversations: rows.filter((c: any) => params.before === undefined || c.updatedAt < params.before).slice(0, params.limit ?? 30) };
  }
  if (op === "assistant.conversation") {
    const turns = [...(w.book[params.id] ?? []), ...asked(params.id)];
    if (w.convDelay?.[params.id]) await new Promise(r => setTimeout(r, w.convDelay[params.id]));
    if (w.failConversation === params.id) throw new ApiError("unavailable", "That chat could not be read.");
    // `?oldservice`: a service that does not say whether the chat has a summary.
    return { turns, context: w.contexts[params.id] ?? null, ...(mode("oldservice") ? {} : { summarised: w.summarised[params.id] === true }) };
  }
  if (op === "assistant.fork") {
    if (w.forkDelay) await new Promise(r => setTimeout(r, w.forkDelay));
    if (w.failFork) throw new ApiError("not_found", "Unknown conversation.");
    const from = w.chats.find((c: any) => c.id === params.id);
    w.chats.push({ ...from, id: "conv-copy", title: `${from.title} (copy)`, updatedAt: at + 100 });
    w.book["conv-copy"] = w.book[params.id].map((t: any) => ({ ...t, id: `${t.id}-copy`, conversationId: "conv-copy", items: t.items.map((i: any) => ({ ...i, id: `${i.id}-copy`, turnId: `${t.id}-copy` })) }));
    return { conversationId: "conv-copy" };
  }
}
const api = { async call(op: string, params: any) {
  if (mode("chats") && ["assistant.conversations", "assistant.conversation", "assistant.fork"].includes(op)) return chatCall(op, params);
  if (op === "task.list" && mode("menus")) {
    w.taskCalls.push(params);
    if (w.taskDelay[params.q ?? ""]) await new Promise(r => setTimeout(r, w.taskDelay[params.q ?? ""]));
    if (w.failTasks) throw new ApiError("internal", "boom");
    return { tasks: menuTasks.filter(t => t.title.toLowerCase().includes((params.q ?? "").toLowerCase())).slice(0, params.limit), next: null };
  }
  if (op === "repo.list" && mode("menus")) { w.repoCalls++; return [{ key: "github.com/acme/web", label: "web", path: "/tmp/fixture/web", branches: [] }, { key: "github.com/acme/api", label: "api", path: "/tmp/fixture/api", branches: [] }]; }
  if (op === "assistant.settings.get") return w.assistantSettings;
  if (op === "assistant.settings.set") {
    w.settingsCalls.push(params);
    if (w.failSettings) { const message = w.failSettings; w.failSettings = null; throw new ApiError("invalid_input", message); }
    if (params.expect_rev !== w.assistantSettings.rev) throw new ApiError("conflict", "Assistant settings changed since you loaded them.", "Reload the settings and try again.");
    const { expect_rev: _rev, ...changes } = params, next = w.assistantSettings = { ...w.assistantSettings, ...changes, rev: w.assistantSettings.rev + 1 };
    w.assistantStatus = { ...w.assistantStatus, configured: true, available: true, account: next.account, ...(places ? { backend: next.backend, cli: next.account === "oc" ? "opencode" : next.backend === "executor" ? "claude-code" : undefined } : {}) };
    return {};
  }
  if (op === "assistant.summarise") {
    w.summaries.push(params);
    if (w.slot) return { summarised: false, reason: "The assistant is summarising a chat. Try again in a moment." };
    // It holds the service's one slot until it ends or is cancelled, as it does.
    const mine = { id: params.id, cancel: () => {} };
    w.slot = mine;
    const cancelled = await new Promise<boolean>(r => { mine.cancel = () => { w.slot = null; r(true); }; setTimeout(() => r(false), w.summaryDelay ?? 0); });
    if (w.slot === mine) w.slot = null;
    const result = cancelled ? { summarised: false, reason: "Cancelled." } : w.summaryResults.shift() ?? { summarised: true };
    if (result.summarised) w.summarised[params.id] = true;
    return result;
  }
  if (op === "assistant.candidates") {
    if (places) return { reads: ["Counts and attention items.", "Titles and states of tasks."], accounts: [
      { account: "oc", backend: "executor", cli: "opencode", available: true, liveTools: true, capabilities: caps(true, true, "none"), models: [{ id: "glm", name: "GLM" }], runners: [] },
      ...(mode("both") ? [{ account: "oc", backend: "pacer", available: true, liveTools: true, capabilities: caps(true, false, "configured"), models: [], runners: [] }] : []),
      { account: "localmodel", backend: "pacer", available: true, liveTools: true, capabilities: caps(true, false, "configured"), models: [{ id: "qwen", name: "Qwen" }], runners: [] },
      { account: "claude-digest", backend: "executor", cli: "claude-code", available: w.checked === true, liveTools: w.checked === true, capabilities: caps(w.checked === true, true, "reported"), ...(w.checked ? {} : { reason: "claude changed since claude-digest passed the ask-mode check." }), models: [{ id: "opus", name: "Opus 5.5" }, { id: "haiku", name: "Haiku 5.5" }], runners: [], isPlanner: true },
      { account: "codex", backend: "executor", cli: "codex", available: true, liveTools: false, capabilities: caps(false, true, "reported"), models: [], runners: [] },
      { account: "broken", backend: "pacer", available: false, liveTools: false, capabilities: caps(false, false, "configured"), reason: "Pacer's assistant needs an update or repair: its native binary is missing or outdated.", models: [], runners: [] },
    ] };
    if (!withExecutors) return { accounts: [{ account: "localmodel", models: [{ id: "qwen", name: "Qwen" }] }, { account: "cloud", models: [{ id: "cloud-model", name: "Cloud model" }] }] };
    return { accounts: [
      { account: "localmodel", backend: "pacer", available: true, liveTools: true, models: [{ id: "qwen", name: "Qwen" }], runners: [{ id: "opencode#localmodel" }] },
      { account: "oc", backend: "executor", cli: "opencode", available: true, liveTools: true, models: [{ id: "glm", name: "GLM" }], runners: [{ id: "opencode#oc" }] },
      { account: "claude-digest", backend: "executor", cli: "claude-code", available: true, liveTools: false, models: [{ id: "sonnet", name: "Sonnet" }], runners: [{ id: "claude#claude-digest" }] },
      { account: "oc-bad", backend: "executor", cli: "opencode", available: false, liveTools: false, reason: "oc-bad has not passed the ask-mode check yet.", models: [{ id: "glm", name: "GLM" }], runners: [{ id: "opencode#oc-bad" }] },
    ] };
  }
  if (op === "assistant.selftest") {
    w.selftestCalls.push(params);
    if (places && mode("passes")) { w.checked = true; return { passed: true }; }
    if (location.search.includes("auth-fail")) {
      return { passed: false, reason: "Failed to authenticate: this login reached its time limit and cannot be renewed" };
    }
    return { passed: false, reason: "opencode is not installed or did not report its version" };
  }
  if (op === "assistant.status") {
    // `statusDelay`: the service answers late, as on a cold start.
    if (w.statusDelay) await new Promise(r => setTimeout(r, w.statusDelay));
    if (location.search.includes("unavailable-ask")) {
      return { available: false, configured: true, account: "oc", reason: "oc failed the ask-mode check: a tool other than pacer's ran: bash", hint: "Run the ask-mode check in Settings › Assistant." };
    }
    if (location.search.includes("unavailable-auth")) {
      return { available: false, configured: true, account: "claude-digest", cli: "claude-code", reason: "claude-digest failed the ask-mode check: Failed to authenticate: this login reached its time limit and cannot be renewed", hint: "Run the ask-mode check in Settings › Assistant." };
    }
    return w.assistantStatus;
  }
  // `?history` loads a conversation long enough to scroll.
  if (op === "assistant.conversations") return { conversations: location.search.includes("history") || mode("running") || mode("race") || mode("slowopen") || mode("conflict") || mode("legacy") || mode("oldservice") ? [{ id: "conv-1" }] : [] };
  if (op === "assistant.conversation" && (mode("race") || mode("slowopen"))) { await new Promise(r => setTimeout(r, mode("slowopen") ? 1500 : 500)); return { turns: [running("turn-1", "What needs me today?")] }; }
  if (op === "assistant.conversation" && mode("legacy")) return { turns: [{ ...turn("please retry the failed task", "turn-old"), cards: [{ ...card, state: "done", result: "Done." }], items: journal("turn-old", "please retry the failed task", "I suggest a retry.") }] };
  // A service from before journals: its turns carry no `items` at all.
  if (op === "assistant.conversation" && mode("oldservice")) { const { items: _none, ...old } = turn("please retry the failed task", "turn-old"); return { turns: [{ ...old, cards: [{ ...card, state: "done", result: "Done." }] }] }; }
  if (op === "assistant.conversation" && mode("conflict")) return { turns: w.refreshed ? [turn("please retry the failed task", "turn-1")] : [] };
  if (op === "assistant.conversation" && mode("running") && mode("hold")) return { turns: [finished.has("turn-run") ? { ...turn("What is still running?", "turn-run"), items: journal("turn-run", "What is still running?", "Finished the check.") } : running("turn-run", "What is still running?")] };
  if (op === "assistant.conversation" && mode("running")) return { turns: [turn("Earlier question", "turn-old"), running("turn-run", "What is still running?")] };
  if (op === "assistant.conversation") return { turns: Array.from({ length: 12 }, (_, i) => { const answer = `Answer ${i}\n${"- a line of detail\n".repeat(6)}`; return { ...turn(`Question ${i}`, `turn-h${i}`), answer, items: journal(`turn-h${i}`, `Question ${i}`, answer) }; }) };
  if (op === "assistant.ask" && mode("hold")) {
    w.askAttempts.push(params);
    if (w.failNextAsk) { const message = w.failNextAsk; w.failNextAsk = null; throw new ApiError("limit", message); }
    // A repeated request id is the same question: the service answers with the turn it already made.
    if (w.askIds[params.requestId]) return w.askIds[params.requestId];
    if (w.askDelay) await new Promise(r => setTimeout(r, w.askDelay));
    if (w.failAfterDelay) { const message = w.failAfterDelay; w.failAfterDelay = null; throw new ApiError("limit", message); }
    if (w.slot) throw new ApiError("conflict", "The assistant is summarising a chat. Try again in a moment.");
    if (runningIds().length) throw new ApiError("busy", "The assistant is still answering the last question.");
    const id = `turn-${++w.askCount}`, conversationId = params.conversationId ?? `conv-${w.askCount}`;
    w.texts[id] = params.text; w.convOf[id] = conversationId; last = params.text; w.asked.push(params);
    return (w.askIds[params.requestId] = { conversationId, turnId: id });
  }
  if (op === "assistant.ask") { last = params.text; w.asked.push(params); return { conversationId: "conv-1", turnId: "turn-1" }; }
  // `failReads`: that many reads of a turn fail, as they do while the connection is down.
  if (op === "assistant.turn" && w.failReads > 0) { w.failReads--; throw new TypeError("Failed to fetch"); }
  if (op === "assistant.turn" && mode("hold")) {
    const id = params.turnId as string, text = w.texts[id] ?? "What is still running?";
    return finished.has(id) ? turn(text, id) : running(id, text);
  }
  if (op === "assistant.turn") {
    if (params.turnId === "turn-run") return finished.has("turn-run") ? { ...turn("What is still running?", "turn-run"), answer: "Finished the check.", items: journal("turn-run", "What is still running?", "Finished the check.") } : running("turn-run", "What is still running?");
    if (mode("drop") && !finished.has(params.turnId)) return running(params.turnId, last);
    // `?stall`: the turn runs until the page sets `stallDone`, long past the poll limit set below.
    if (mode("stall") && !w.stallDone) return running(params.turnId, last);
    return turn(last, params.turnId);
  }
  if (op === "assistant.cancel") {
    w.cancelled.push(params.turnId);
    if (w.slot?.id === params.turnId) { w.slot.cancel(); return { cancelled: true }; }
    // `cancelReplies`: one reply per press, each after its own delay.
    const reply = w.cancelReplies?.shift();
    if (reply) { if (reply.cancelled) setTimeout(() => w.finishTurn(params.turnId, "cancelled"), 100); await new Promise(r => setTimeout(r, reply.after ?? 0)); return reply; }
    // `cancelResult` set by the page: the service says the turn had already ended, and the page ends it itself.
    if (w.cancelResult) return w.cancelResult;
    if (mode("hold")) setTimeout(() => w.finishTurn(params.turnId, "cancelled"), w.cancelDelay ?? 150);
    return { cancelled: true };
  }
  if (op === "assistant.card.refresh") { w.refreshes.push(params); w.refreshed = true; return {}; }
  if (op === "assistant.card.record") { w.recorded.push(params); if (mode("recordfail") && params.state === "done") throw new Error("offline"); return {}; }
  // `?failretry`: the first retry is refused; `?recordfail`: the service cannot record a finished card.
  if (op === "dispatch.retry" && mode("failretry") && !w.retryFailed) { w.retryFailed = true; throw Object.assign(new Error("The task is already running."), { code: "not_allowed" }); }
  if (op === "dispatch.retry" && mode("conflict") && !w.refreshed) throw Object.assign(new Error(mode("ineligible") ? "Work is not eligible for another attempt" : "Work revision changed; reload before retrying"), { code: "conflict" });
  // The card was made at revision 3: `?ineligible` refuses the retry of a task that has not moved since.
  if (op === "task.get") return { id: params.id, rev: mode("ineligible") ? 3 : 4 };
  if (op === "dispatch.retry" || op === "dispatch.stop") { w.recorded.push({ op, params }); return {}; }
  if (op === "account.list") return [
    { name: "localmodel", label: "Local model", usage: "unmetered", connection: { base_url_host: "localhost:1234" } },
    { name: "cloud", label: "Cloud", usage: "metered", connection: { base_url_host: "api.example.test" } },
    { name: "oc", label: "Local model", usage: "unmetered", connection: { base_url_host: "localhost:1234" } },
    { name: "claude-digest", label: "Claude digest", usage: "unmetered", connection: { base_url_host: "localhost:1234" } },
    { name: "codex", label: "My Codex", usage: "metered", usageState: { figure: { usedPct: 100, window: "weekly", resetsAt: at + 2 * 86400 }, limit: { until: at + 2 * 86400, observedAt: at, manual: false }, verdict: "EXHAUSTED", source: "provider-cli", windows: [], observedAt: at, freshness: "fresh" } },
    { name: "oc-bad", label: "Unchecked", usage: "unmetered", connection: { base_url_host: "localhost:1234" } },
  ];
  return {};
}, hello: async () => ({}), snapshot: async () => ({}) };
// The stream replies after a short delay so the generating state can be observed.
const realFetch = window.fetch.bind(window);
window.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
  const url = String(input);
  const match = /\/v3\/assistant\/turns\/([^/]+)\/stream$/.exec(url);
  if (!match) return realFetch(input, init);
  const id = decodeURIComponent(match[1]!);
  w.streams.push(id);
  init?.signal?.addEventListener("abort", () => w.aborted.push(id));
  const attempt = w.streams.filter((s: string) => s === id).length;
  const enc = new TextEncoder();
  const body = new ReadableStream({ start(c) {
    const send = (f: unknown) => c.enqueue(enc.encode(`data: ${JSON.stringify(f)}\n\n`));
    const end = (at: number, state = "done") => setTimeout(() => { finished.add(id); send({ done: { state } }); c.close(); }, at);
    const question = journal(id, w.texts[id] ?? (last || "What is still running?"), null);
    if (mode("hold")) {
      controllers.set(id, { send, close: () => c.close() });
      send({ snapshot: question }); send({ status: "Thinking…" });
      if (finished.has(id)) w.finishTurn(id, w.turnStates[id]);
      // `?hold&stall`: each stream drops at once, so the poll limit set below is soon reached while the turn still runs.
      else if (mode("stall")) setTimeout(() => { if (controllers.delete(id)) c.close(); }, 50);
    } else if (mode("stream")) {
      // `?stream`: a while of thinking, then the answer written a few words at a time, as Claude Code streams it.
      send({ status: "Thinking…" });
      // `?stream&list`: the answer ends in a list while it is written.
      for (let n = 1; n <= 8; n++) setTimeout(() => send({ delta: n === 4 ? (mode("list") ? "word four:\n\n- " : "word four,\n\n") : mode("list") && n > 4 ? `word ${n}\n- ` : `word ${n} ` }), 700 + n * 180);
      end(700 + 9 * 180 + 400);
    } else if (mode("reset")) {
      // `?reset`: a resumed run streams a fragment and fails; the retried run sends its answer in one burst.
      send({ status: "Thinking…" });
      setTimeout(() => send({ delta: `${"A fragment from the failed run ".repeat(12)}` }), 300);
      setTimeout(() => send({ reset: true }), 1500);
      setTimeout(() => send({ delta: BURST }), 1800);
      end(1860);
    } else if (mode("burst") || mode("flood")) {
      // `?burst`: the whole answer in one delta, as Claude Code sends the text it writes after a tool call, then the end.
      send({ status: "Thinking…" });
      setTimeout(() => send({ delta: BURST }), 500);
      end(560);
    } else if (mode("deltas")) {
      send({ status: "Thinking…" });
      for (let n = 1; n <= 5; n++) setTimeout(() => send({ delta: `piece ${n} ` }), n * 120);
      end(900);
    } else if (mode("live")) {
      // One finished line, one still running, one failed; the turn stays live long enough to look at.
      send({ snapshot: [...question, tool(id, 2), tool(id, 3, { state: "running", ms: null, output: null, verb: "Checked", target: "Claude weekly usage", category: "usage" }), tool(id, 4, { state: "failed", verb: "Read", target: "task Fix updater banner", output: "The task could not be read." })] });
      end(2500);
    } else if (mode("stall")) {
      send({ snapshot: question });
      setTimeout(() => c.close(), 100);
    } else if (mode("drop") && attempt === 1) {
      send({ snapshot: [...question, tool(id, 2)] });
      setTimeout(() => c.close(), 150);
    } else if (mode("drop")) {
      send({ snapshot: [...question, tool(id, 2)] });
      setTimeout(() => send({ delta: "Back again." }), 100);
      end(300);
    } else if (mode("running")) {
      send({ snapshot: [...question, tool(id, 2, { state: "running", ms: null, output: null })] });
      end(700);
    } else {
      send({ status: "Thinking…" });
      setTimeout(() => { send({ delta: "partial text that must not be announced" }); }, 300);
      end(900);
    }
  } });
  return Promise.resolve(new Response(body, { headers: { "content-type": "text/event-stream" } }));
}) as typeof fetch;
const state = { ...initialState(), connected: true, snapshot: fixture as any, features: { readModel: true, ops: new Set(["assistant.status", "assistant.fork", ...(places || mode("menus") ? ["assistant.summarise"] : [])]) } };
if (mode("stall")) followLimits.rounds = 2;
if (mode("deadreads")) Object.assign(followLimits, { readFailures: 2, backoffMs: 50 });
w.swapped = [] as string[];
// `?latescreen`: a hosted view that mounts when the page calls `showScreen` (a lazy screen chunk arriving), and that
// keeps claiming its heading, as the workspace's position restore does for a second after it activates.
const lateKey = workspaceKey("late-screen");
function LateScreen() {
  useViewPosition(lateKey, true);
  const [extra, setExtra] = useState(0);
  w.mutateScreen = () => setExtra(n => n + 1);
  return <div data-workspace-root={lateKey}><h1>Late screen</h1>{Array.from({ length: extra }, (_, n) => <p key={n}>more {n}</p>)}</div>;
}
function App() {
  const [late, setLate] = useState(false);
  w.showScreen = () => setLate(true);
  // `swapApi` replaces the api object, as a reconnect does; calls through the new one are listed in `swapped`.
  const [current, setCurrent] = useState<typeof api>(api);
  w.swapApi = () => setCurrent({ ...api, call: (op: string, params: any) => { w.swapped.push(op); return api.call(op, params); } });
  const [hash, setHash] = useState(location.hash || "#/dispatch");
  useEffect(() => { const update = () => setHash(location.hash); addEventListener("hashchange", update); update(); keys.setScope((resolveRoute(hash) as Route).name); return () => removeEventListener("hashchange", update); }, [hash]);
  const route = resolveRoute(hash) as Route;
  const [connected, setConnected] = useState(true);
  w.setConnected = setConnected;
  w.hash = hash;
  const [ended, setEnded] = useState(false), [ops, setOps] = useState(state.features.ops);
  w.endSession = () => setEnded(true); w.ops = ops; w.setOps = (names: string[]) => setOps(new Set(names));
  // `bump` is another window's change to the chats, as the service's event reports it.
  const [changes, setChanges] = useState(0);
  w.bump = () => setChanges(n => n + 1);
  const shown = { ...state, invalidations: { assistant: changes }, connected, sessionEnded: ended, features: { ...state.features, ops } };
  return <TaskContext.Provider value={{ api: current as any, state: shown }}><NavigationProvider route={route}>
    <Layout route={route} state={shown} title="Dispatch">
      {route.name === "assistant" ? <AssistantSlot /> : <Page width="full">{late && <LateScreen />}<PageBody><Section title="Work" description="Sample page."><Button>Sample action</Button></Section></PageBody></Page>}
    </Layout>
  </NavigationProvider></TaskContext.Provider>;
}
w.pageEscapes = 0;
// Page shortcuts, as a task page registers them ("s" stops a session): nothing typed in the sheet may run one.
w.pageKeys = [] as string[];
for (const k of ["s", "g t", "Enter", "Meta-9"]) keys.register({ keys: k, label: `Page ${k}`, scope: "global", run: () => { w.pageKeys.push(k); } });
keys.register({ keys: "Escape", label: "Page Escape", scope: "global", run: () => { w.pageEscapes++; } });
attachKeyRegistry(keys, window);
render(<App />, document.getElementById("app")!);
w.unmount = () => render(null, document.getElementById("app")!);
