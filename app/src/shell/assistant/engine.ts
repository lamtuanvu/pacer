import { pageFocus } from "../../workspace/activation";
import { useWorkspaceKey, useWorkspaceState } from "../../workspace/state";
import { workspaceManager } from "../../workspace/manager";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import type { JournalItem } from "../../../../src/assistant/journal";
import type { ContextFigure } from "../../../../src/assistant/reported";
import type { ActionCard, AssistantScope, TurnView } from "../../../../src/assistant/types";
import { ApiError } from "../../data/api";
import { keys } from "../../keys/instance";
import { hrefFor, routes, type Route } from "../../router";
import { assistantSizeShortcut } from "../../keys/registry";
import { useTaskContext } from "../../screens/task-shared";
import type { AssistantCli } from "../../../../src/view-model/copy";
import { assistantEntry, assistantView } from "../assistant-entry";
import { assistantPreferences, watchAssistantPreferences } from "../assistant-preferences";
import type { QueueHold } from "./QueueCard";
import { QUEUE_FULL, QUEUE_LIMIT, enqueue, list as listQueue, mark as markQueued, remove as removeQueued, toHead, type QueuedFollowUp } from "./queue";
import { cardLabel, type ScopeChoice, defaultScope, reduceItems, requestId, rowsFor, scopeChoices, stateLine, type Row } from "./model";
import { forgetReveal } from "./reveal";
import { useChats } from "./chats";
import { addPills, parsePills, toMention, type Pill } from "./menus";
import { followTurn } from "./follow";
import { summariseChat } from "./summarise";
import { useDrafting, useSheetKeys } from "./composing";
import type { ChatPlace, Place } from "./places";
import type { Start } from "./RunsOn";

interface Status { available: boolean; configured: boolean; account?: string; /** A service from before chats had a place of their own does not say. */ backend?: Place["backend"]; model?: string; cli?: AssistantCli; reason?: string; hint?: string; retention?: { days: number } }
/** Why queued follow-ups are not sending: the user stopped the answer, it did not finish, or the last ask failed. A question the service takes clears it. */
type Hold = { kind: "stopped" } | { kind: "unfinished" } | { kind: "failed"; /** The queued item that was refused, or null for a typed question. */ itemId: string | null; error: string };
/** What `send` reports: whether the service took the question, and why not when an ask failed. */
interface Sent { sent: boolean; error?: string }
interface SendOptions { scope?: AssistantScope; /** A queued question's own; the composer's text takes the draft's. */ mentions?: Pill[]; newConversation?: boolean; conversationId?: string; requestId?: string; /** The composer's text, when it is what is being asked: it leaves the field at once and comes back if the ask fails. */ draft?: string; onAccepted?: () => void }

/** The turn being followed. `turnId` is null until the service has accepted the question. */
interface Pending { turnId: string | null; question: string; status: string }

/** One chat as the service sends it; one from before the context meter sends no `context`. */
interface Conversation { turns: TurnView[]; context?: ContextFigure | null }
/** Why the chat on screen cannot be used yet: it is being read, or that failed. */
interface ChatLoad { id: string; error: string | null }
interface ChatState { hold: Hold | null; armed: boolean }
const IDLE: ChatState = { hold: null, armed: false };
const SCOPE_KEY = "pacer.assistant.scope";
const savedScope = () => { try { return sessionStorage.getItem(SCOPE_KEY) ?? "dispatch"; } catch { return "dispatch"; } };
/** A summary asked for from the composer: the chat it is for, and how it went. */
interface Summary { chat: string; state: "running" | "done" | "failed"; text: string }
/** A draft's mentions, kept as text beside it (the store of drafts keeps strings). */
const pillField = (chat?: string) => chat ? `draft:assistant-mentions:${chat}` : "draft:assistant-mentions";
const draftField = (chat?: string) => chat ? `draft:assistant:${chat}` : "draft:assistant";

/**
 * The assistant's one engine: the chat on screen, the turn being followed, its drafts, queue and proposals. The sheet and
 * the full view are two faces of it, and only one is on screen at a time, so there is never a second follower or sender.
 */
export function useAssistant({ route, repo, repoLabel, onNewTask, narrow = false }: {
  route: { name: string; id?: string; query?: Route["query"] }; repo: string | null; repoLabel: string | null; onNewTask: () => void; narrow?: boolean;
}) {
  const context = useTaskContext();
  const api = context?.api;
  const layer = useRef<HTMLDivElement>(null);
  // `#/assistant` opens the full view: the sheet, expanded. Leaving the address leaves it.
  const onPage = route.name === "assistant", onPageRef = useRef(onPage); onPageRef.current = onPage;
  const narrowRef = useRef(narrow); narrowRef.current = narrow;
  /** The face on screen: what "in the assistant" means for focus and keys. Sheet and full view are one element. */
  const surface = layer;
  // Where Collapse and Close return from `#/assistant`: the last page that was not the full view.
  const back = useRef(hrefFor(routes.dispatch(), route.query));
  if (!onPage && typeof location !== "undefined" && !location.hash.startsWith("#/assistant")) back.current = location.hash || "#/";
  /** How the full view's address is being left: by Collapse (the sheet stays open), by Close, or by the app's navigation. */
  const leaving = useRef<"sheet" | "closed" | null>(null);
  /** The assistant itself is changing the address, so the navigation that follows is not the app's. */
  const ownMove = useRef(false);
  const [preferences, setPreferences] = useState(assistantPreferences);
  useEffect(() => watchAssistantPreferences(() => setPreferences(assistantPreferences())), []);
  const [status, setStatus] = useState<Status | null>(null);
  const [open, setOpen] = useState(false);
  const [turns, setTurns] = useState<TurnView[]>([]), turnsRef = useRef(turns); turnsRef.current = turns;
  const [conversationId, setConversationId] = useState<string | undefined>();
  const [pending, setPending] = useState<Pending | null>(null);
  // The journal items streamed for the turn being followed; they join `turns` rows until the turn is read from the service.
  const [live, setLive] = useState<JournalItem[]>([]);
  // Each chat keeps its own unsent draft; the one without a chat belongs to the next new chat.
  const draftKey = useWorkspaceKey(undefined, "assistant"), draftKeyRef = useRef(draftKey); draftKeyRef.current = draftKey;
  const [text] = useWorkspaceState(draftKey, draftField(conversationId), "");
  const setDraft = useCallback((chat: string | undefined, next: string | ((now: string) => string)) => {
    const key = draftKeyRef.current, field = draftField(chat);
    workspaceManager.set(key, field, typeof next === "function" ? next(workspaceManager.get(key, field, "")) : next);
  }, []);
  const [pillText] = useWorkspaceState(draftKey, pillField(conversationId), "");
  const mentions = useMemo(() => parsePills(pillText), [pillText]);
  const pillsOf = useCallback((chat: string | undefined) => parsePills(workspaceManager.get(draftKeyRef.current, pillField(chat), "")), []);
  const setPills = useCallback((chat: string | undefined, next: Pill[]) => workspaceManager.set(draftKeyRef.current, pillField(chat), next.length ? JSON.stringify(next) : ""), []);
  const join = (now: string, more: string) => now && more ? `${now} ${more}` : now || more;
  /** What was typed before the chat was known joins that chat's draft. */
  const adoptDraft = useCallback((chat: string) => {
    const unnamed = workspaceManager.get(draftKeyRef.current, draftField(), "");
    if (unnamed) { setDraft(undefined, ""); setDraft(chat, now => join(now, unnamed)); }
    const pills = pillsOf(undefined);
    if (pills.length) { setPills(undefined, []); setPills(chat, addPills(pillsOf(chat), pills)); }
  }, [setDraft, pillsOf, setPills]);
  const active = open || onPage;
  const { drafting, typed, end: endDraft } = useDrafting(active);
  const inSheet = useSheetKeys(surface, active);
  const [notice, setNotice] = useState<string | null>(null);
  // The chosen context outlives a reload of this window, as the repository in the address does.
  const [scopeValue, setScopeValue] = useState(savedScope);
  useEffect(() => { try { sessionStorage.setItem(SCOPE_KEY, scopeValue); } catch { /* kept for this page only */ } }, [scopeValue]);
  // The sheet's size and the full view's panels, kept for this browser.
  const [view, setView] = useState(assistantView.get);
  useEffect(() => assistantView.watch(() => setView(assistantView.get())), []);
  // Each open reads what was last chosen, in any window of this browser, before it is drawn.
  const openedRef = useRef(false);
  useLayoutEffect(() => { if (open && !openedRef.current) setView(assistantView.reload()); openedRef.current = open; }, [open]);
  // The address forces the full view, except in the moment Collapse is leaving it, before the route has caught up. An address
  // that points at the assistant again (back before the route ever left) supersedes that leave.
  const atAddress = typeof location !== "undefined" && location.hash.startsWith("#/assistant");
  if (onPage && atAddress && leaving.current) { leaving.current = null; ownMove.current = false; }
  const expanded = (onPage && !(leaving.current === "sheet" && !atAddress)) || view.expanded;
  // How full the chat on screen is: from its last read, then live.
  const [contextFigure, setContextFigure] = useState<ContextFigure | null>(null);
  // One summary at a time: the service refuses every question while it writes one.
  const [summary, setSummary] = useState<Summary | null>(null), summaryRef = useRef(summary);
  const changeSummary = useCallback((next: Summary | null) => { summaryRef.current = next; setSummary(next); }, []);
  const summarising = summary?.state === "running";
  // Counts questions sent, so the log returns to the newest message even when the reader had scrolled up.
  const [sent, setSent] = useState(0);
  const scopeButton = useRef<HTMLButtonElement>(null), loaded = useRef(false);
  // The one turn being followed. Replacing or dropping it detaches the old follower, which writes nothing more; the turn keeps running on the service.
  const follower = useRef<{ turnId: string; abort: AbortController } | null>(null);
  // Turns left running when their chat was: what became of one is taken into account when its chat is opened again.
  const left = useRef<Record<string, { turnId: string; question: string }>>({});
  const chats = useChats(api), refreshChats = useRef(chats.refresh); refreshChats.current = chats.refresh;
  const listChats = () => void refreshChats.current().catch(() => undefined);
  // The chat on screen is still being read (or could not be): nothing is asked or sent in it until then.
  const [chatLoad, setChatLoad] = useState<ChatLoad | null>(null), loadRef = useRef<ChatLoad | null>(null);
  const changeLoad = useCallback((next: ChatLoad | null) => { loadRef.current = next; setChatLoad(next); }, []);
  const [forking, setForking] = useState(false), [forkError, setForkError] = useState<string | null>(null);
  // Bumped whenever the conversation changes or a question is sent, so a slower request started earlier lands nowhere.
  const epoch = useRef(0);
  // A new chat started from "Where this chat runs": the chat it leaves, and whether that one's summary comes along with the first question.
  const [seed, setSeed] = useState<{ from: string | null; title: string; /** Whether the chat it leaves has a summary, when the service said. */ has?: boolean } | null>(null), seedRef = useRef(seed);
  const changeSeed = useCallback((next: typeof seed) => { seedRef.current = next; setSeed(next); }, []);
  // A turn left running by the poll limit or a lost connection. Reopening the sheet, or reconnecting, follows it again.
  const stalled = useRef<{ turnId: string; question: string; chat?: string } | null>(null);
  const conversationRef = useRef<string | undefined>(undefined); conversationRef.current = conversationId;
  // Follow-ups typed while a turn runs, of the chat on screen. Storage holds every chat's; a chat only ever sends its own.
  const [followUps, setFollowUps] = useState<QueuedFollowUp[]>([]);
  // Follow-ups typed while a new chat's first question is on its way: they join its queue once the service has named the chat.
  const [early, setEarly] = useState<QueuedFollowUp[]>([]);
  const earlyRef = useRef(early);
  const changeEarly = useCallback((items: QueuedFollowUp[]) => { earlyRef.current = items; setEarly(items); }, []);
  // What holds the queue, and whether a turn of the chat has ended: kept for each chat, so no chat inherits another's.
  // `armed` is true once a turn followed by this page has ended: only then may the queue send by itself. A reloaded page waits for that or for "Send now".
  const [chatStates, setChatStates] = useState<Record<string, ChatState>>({});
  // Mirrored in a ref so the code that sends reads what was just decided, not the last render's copy.
  const chatRef = useRef(chatStates);
  const patchChat = useCallback((chat: string | undefined, patch: (now: ChatState) => Partial<ChatState>) => {
    if (!chat) return;
    const now = chatRef.current[chat] ?? IDLE;
    chatRef.current = { ...chatRef.current, [chat]: { ...now, ...patch(now) } };
    setChatStates(chatRef.current);
  }, []);
  /** A turn of this chat ended. Only a finished answer sends the queue on; one the user stopped or that failed leaves it paused. */
  const turnEnded = useCallback((chat: string | undefined, state: TurnView["state"]) => patchChat(chat, now => ({ armed: true, hold: state === "cancelled" ? { kind: "stopped" } : now.hold ?? (state === "error" || state === "refused" ? { kind: "unfinished" } : null) })), [patchChat]);
  // The follow-up being sent (for the cards), beside `claim`, which is read synchronously.
  const [claiming, setClaiming] = useState<string | null>(null);
  const [queueNote, setQueueNote] = useState<string | null>(null);
  // The follow-up being sent, so a re-render, a reconnect or "Send now" racing the end of the turn cannot send it twice.
  const claim = useRef<string | null>(null);
  // A question is on its way to the service and its turn is not followed yet: that question's epoch, or 0. A chat that is left does not block the next.
  const asking = useRef(0);
  const { hold, armed } = (conversationId ? chatStates[conversationId] : undefined) ?? IDLE;
  // What a screen reader is told, once, when a turn finishes (the log itself announces nothing from a turn).
  const [announcement, setAnnouncement] = useState("");
  // The full view keeps the task the sheet was opened on; "Back to sheet" returns there.
  const taskRef = useRef<string | null>(null);
  if (!onPage) taskRef.current = route.name === "sessions" && route.id ? route.id : null;
  const taskId = taskRef.current;
  const choices: ScopeChoice[] = useMemo(() => scopeChoices({ taskId, repo, repoLabel }), [taskId, repo, repoLabel]);
  const scope: AssistantScope = (choices.find(c => c.value === scopeValue) ?? choices[choices.length - 1]!).scope;

  const refresh = useCallback(async () => {
    if (!api) return;
    try { const next = await api.call<Status>("assistant.status", {}); setStatus(next); assistantEntry.setAvailable(next.available); }
    catch { setStatus(null); assistantEntry.setAvailable(false); }
  }, [api]);
  useEffect(() => { void refresh(); const t = setInterval(() => { if (typeof document !== "undefined" && document.visibilityState !== "visible") return; void refresh(); }, 60_000); const onVisibility = () => { if (document.visibilityState === "visible") void refresh(); }; if (typeof document !== "undefined") document.addEventListener("visibilitychange", onVisibility); return () => { clearInterval(t); if (typeof document !== "undefined") document.removeEventListener("visibilitychange", onVisibility); }; }, [refresh]);

  const resumeStalled = () => {
    const left = stalled.current;
    if (!left || follower.current || asking.current) return;
    stalled.current = null; setNotice(null);
    void trackRef.current(left.turnId, left.question, [], left.chat);
  };
  const focusEntry = () => surface.current?.querySelector<HTMLElement>("[data-autofocus]")?.focus({ preventScroll: true });
  /** Leaves `#/assistant` for the page the user was on, with the sheet left open or closed. */
  const leavePage = (to: "sheet" | "closed") => { leaving.current = to; ownMove.current = true; location.hash = back.current; };
  // `fullRef` is also set at once by every change of size, so keys pressed within one frame see the new size.
  const fullRef = useRef(false);
  const close = useCallback(() => { fullRef.current = false; if (onPageRef.current) leavePage("closed"); else setOpen(false); }, []);
  // On `#/assistant` the shortcut that opens the sheet closes the full view, as it closes the sheet; a request to open it goes to the composer.
  const toggle = useCallback((next?: boolean) => {
    // While Collapse or Close is taking the address back to the page, a press acts on the sheet that is left there.
    if (!onPageRef.current || leaving.current) {
      setOpen(o => { const now = next ?? !o; if (leaving.current) leaving.current = now ? "sheet" : "closed"; return now; });
      return;
    }
    if (next === true) focusEntry(); else leavePage("closed");
  }, []);
  /** Expand: the sheet becomes the full view in place, with no change of address. Opening a closed sheet opens it expanded. */
  const expand = useCallback(() => { fullRef.current = !narrowRef.current; assistantView.set({ expanded: true }); setOpen(true); }, []);
  /** Collapse: the full view becomes the sheet. From `#/assistant`, over the page the user came from. */
  const collapse = useCallback(() => { fullRef.current = false; assistantView.set({ expanded: false }); setOpen(true); if (onPageRef.current) leavePage("sheet"); }, []);
  fullRef.current = open && expanded && !narrow;
  const toggleSize = useCallback(() => { if (fullRef.current) collapse(); else expand(); }, [collapse, expand]);
  /** Escape collapses the full view first; the next one closes the sheet. */
  const escape = useCallback(() => { if (fullRef.current) collapse(); else close(); }, [collapse, close]);
  // The address opens the full view; leaving it by Collapse keeps the sheet open, by anything else closes it.
  const wasOnPage = useRef(false);
  useEffect(() => {
    const before = wasOnPage.current; wasOnPage.current = onPage;
    if (onPage) { setOpen(true); return; }
    if (!before) return;
    const how = leaving.current; leaving.current = null;
    if (how !== "sheet") setOpen(false);
  }, [onPage]);
  // The app's own navigation under the full view opened in place gives the new page room: the full view collapses to the sheet.
  // Not when the assistant moved the address itself (Collapse or Close from `#/assistant`), nor when leaving `#/assistant`,
  // which its own effect handles: a size chosen in between (⇧⌘E right after Escape) stays.
  const where = `${route.name}:${route.id ?? ""}`, wasWhere = useRef(where);
  useLayoutEffect(() => {
    const before = wasWhere.current, own = ownMove.current;
    if (before === where) return;
    wasWhere.current = where; ownMove.current = false;
    if (!onPage && !own && !before.startsWith("assistant:") && fullRef.current) assistantView.set({ expanded: false });
  }, [where]);
  const connected = !!context?.state.connected;
  useEffect(() => {
    if (!active) return;
    void refresh();
    setScopeValue(previous => defaultScope(choices, previous));
    resumeStalled();
  }, [active]);
  useEffect(() => {
    if (!active || loaded.current || conversationRef.current || asking.current || !api) return;
    loaded.current = true;
    // History is kept in the service, so every window shows the same conversation.
    const started = epoch.current;
    void refreshChats.current().then(async list => {
      const id = list[0]?.id;
      if (!id) return;
      const conversation = await api.call<Conversation>("assistant.conversation", { id });
      // The reader already sent a question or changed conversation while this loaded: it is no longer theirs to show.
      if (epoch.current !== started) return;
      adoptDraft(id); showChat(id, conversation);
    }).catch(() => { loaded.current = epoch.current !== started; });
  }, [active, connected]);
  // The list follows what other windows and finished answers change.
  const revision = context?.state.invalidations?.assistant ?? 0;
  useEffect(() => { if (active && revision) { listChats(); void catchUp(); } }, [active, revision]);

  useEffect(() => { if (active && connected) resumeStalled(); }, [connected]);
  const failure = (error: unknown) => error instanceof ApiError ? (error.hint ? `${error.message} ${error.hint}` : error.message) : "The assistant could not be reached. Try again.";
  /** Stops following the turn, if any, and forgets what it showed. The turn is left running on the service. */
  const detach = useCallback(() => {
    epoch.current++; stalled.current = null; asking.current = 0;
    follower.current?.abort.abort(); follower.current = null;
    setPending(null); setLive([]);
  }, []);
  /** Leaves the chat on screen as it is: its turn keeps running, its draft, queue and proposals stay with it. */
  const leave = useCallback(() => {
    const chat = conversationRef.current, running = follower.current ?? stalled.current;
    if (chat && running) left.current[chat] = { turnId: running.turnId, question: "" };
    // Text queued for a chat that has no name yet goes back to the new chat's draft: it is neither lost nor asked in another chat.
    const unsent = earlyRef.current.map(i => i.text).join(" ");
    if (unsent) { setPills(undefined, addPills(pillsOf(undefined), earlyRef.current.flatMap(i => i.mentions ?? []))); changeEarly([]); setDraft(undefined, now => join(now, unsent)); }
    detach(); changeLoad(null); changeSeed(null); setTurns([]); setContextFigure(null); setNotice(null); setForkError(null); setQueueNote(null);
  }, [detach, changeEarly, changeLoad, changeSeed, setDraft, pillsOf, setPills]);
  const startConversation = useCallback(() => { leave(); loaded.current = true; conversationRef.current = undefined; setConversationId(undefined); }, [leave]);
  /** Puts a chat's turns on screen and follows the one still running (another window's, or from before), which is not hidden. */
  const showChat = (id: string, { turns: all, context: figure }: Conversation) => {
    setContextFigure(figure ?? null);
    conversationRef.current = id; setConversationId(id); setTurns(all.filter(t => t.state !== "running"));
    const running = all[all.length - 1], before = left.current[id], known = all.find(t => t.id === before?.turnId);
    delete left.current[id];
    if (known && known.state !== "running") turnEnded(id, known.state);
    // A question taken after these turns were read.
    if (before && !known) void trackRef.current(before.turnId, before.question, [], id);
    else if (running?.state === "running") void trackRef.current(running.id, running.question, running.items, id);
  };
  /** Adds the turns another window asked in the chat on screen. What this window already shows of it stays as it is here. */
  const catchUp = async () => {
    const id = conversationRef.current, started = epoch.current;
    const idle = () => conversationRef.current === id && epoch.current === started && !follower.current && !asking.current && !loadRef.current && !stalled.current;
    if (!api || !id || !idle()) return;
    const read = await api.call<Conversation>("assistant.conversation", { id }).catch(() => null), all = read?.turns;
    if (!all || !idle()) return;
    const here = new Set(turnsRef.current.map(t => t.id)), newest = all[all.length - 1];
    if (!newest || all.every(t => here.has(t.id))) return;
    // In the service's order: a turn asked before one of this window's can be read after it.
    const ids = new Set(all.map(t => t.id));
    setTurns(now => [...all.filter(t => t.state !== "running" || now.some(x => x.id === t.id)).map(t => now.find(x => x.id === t.id) ?? t), ...now.filter(t => !ids.has(t.id))]);
    if (here.has(newest.id)) return;
    // This window's own newest answer has brought its figure with it.
    setContextFigure(read.context ?? null);
    if (newest.state === "running") void trackRef.current(newest.id, newest.question, newest.items, id);
    else setAnnouncement((newest.state === "done" ? newest.answer : stateLine(newest.state, newest.error)) ?? "");
  };
  const openChat = async (id: string) => {
    if (!api || (id === conversationRef.current && !loadRef.current && !stalled.current)) return;
    leave(); endDraft();
    loaded.current = true;
    const mine = epoch.current;
    conversationRef.current = id; setConversationId(id); changeLoad({ id, error: null }); setSent(n => n + 1); setAnnouncement("");
    try {
      const conversation = await api.call<Conversation>("assistant.conversation", { id });
      if (epoch.current !== mine) return;
      changeLoad(null); showChat(id, conversation);
      return true;
    } catch (error) { if (epoch.current === mine) changeLoad({ id, error: failure(error) }); }
  };
  /** Copies the chat on screen and shows the copy, unless the user has moved on meanwhile. */
  const fork = async () => {
    const id = conversationRef.current;
    if (!api || !id || forking) return;
    const started = epoch.current;
    setForking(true); setForkError(null);
    try {
      const copy = await api.call<{ conversationId: string }>("assistant.fork", { id });
      listChats();
      if (epoch.current === started && conversationRef.current === id) { if (await openChat(copy.conversationId)) setAnnouncement("Copied. You are in the copy now."); }
    } catch (error) { if (epoch.current === started) setForkError(failure(error)); }
    finally { setForking(false); }
  };
  const chatRow = conversationId ? chats.rows?.find(c => c.id === conversationId) : undefined;
  // A chat that is not among the rows read runs where its newest answer came from.
  const account = conversationId ? chatRow ? chatRow.account : turns[turns.length - 1]?.account : null;
  const place: ChatPlace | null = account ? { account, backend: chatRow?.backend ?? null } : null;
  // The chat on screen runs elsewhere than the assistant answers now: the service refuses a question in it.
  const moved = !!place && !!status?.account && !!status.backend && (place.account !== status.account || (!!place.backend && place.backend !== status.backend));
  const movedRef = useRef(moved); movedRef.current = moved;
  /** Why the chat on screen cannot be summarised now, in words. */
  const summariseBlocked = !context?.state.features?.ops?.has("assistant.summarise") ? "This pacer service cannot summarise a chat."
    : summarising ? summary!.chat === conversationId ? "It is being summarised now." : "Another chat is being summarised."
    : chatLoad ? "This chat is still loading." : !conversationId && !pending ? "There is nothing to summarise yet." : pending ? "Wait for the answer to finish."
    : !turns.length ? "There is nothing to summarise yet." : !connected ? "pacer is reconnecting." : !status?.available ? "The assistant is unavailable."
    : moved ? "This chat runs on another agent." : null;
  /** Summarises the chat on screen. It can take two minutes: the chat can be left, and a question typed in it meanwhile waits in its queue. */
  const summarise = async () => {
    const id = conversationRef.current;
    if (!api || !id || summariseBlocked) return;
    changeSummary({ chat: id, state: "running", text: "Summarising this chat. It can take up to two minutes. You can keep working." });
    setAnnouncement("Summarising this chat.");
    let reason: string | null;
    try {
      const result = await summariseChat(api, id);
      reason = result.summarised ? null : result.reason ?? "The chat could not be summarised.";
    } catch (error) { reason = failure(error); }
    const text = reason ? `Not summarised: ${reason}` : "Older messages are summarised. The next answer starts from the summary.";
    if (!reason && conversationRef.current === id) setContextFigure(null);
    changeSummary({ chat: id, state: reason ? "failed" : "done", text }); setAnnouncement(text);
  };
  const title = chatRow?.title ?? turns[0]?.question ?? pending?.question ?? (chatLoad ? "Chat" : "New chat");
  /** A new chat where the settings now point, after the user chose that. The chat on screen is left as it is. */
  const startHere = async (start: Start) => {
    const from = conversationRef.current;
    const left = from && start === "summary" ? await api?.call<{ summarised?: boolean }>("assistant.conversation", { id: from }).catch(() => undefined) : undefined;
    await refresh();
    // Another chat was opened meanwhile.
    if (conversationRef.current !== from) return;
    startConversation(); endDraft();
    if (from && start !== "new") changeSeed({ from: start === "summary" && left?.summarised !== false ? from : null, title, has: left?.summarised });
    requestAnimationFrame(focusEntry);
  };
  useEffect(() => { setFollowUps(conversationId ? listQueue(conversationId) : []); }, [conversationId]);
  // Unmounting also bumps the epoch, so a fetch or question still in flight cannot start a follower afterwards.
  useEffect(() => () => { epoch.current++; conversationRef.current = undefined; stalled.current = null; follower.current?.abort.abort(); follower.current = null; }, []);

  /** Follows one turn to its end and then reads it from the service. One follower at a time, and only for the conversation on screen. */
  const track = useCallback(async (turnId: string, question: string, seed: JournalItem[] = [], chat?: string) => {
    if (!api || follower.current?.turnId === turnId) return;
    follower.current?.abort.abort();
    const mine = { turnId, abort: new AbortController() };
    follower.current = mine;
    const own = () => follower.current === mine;
    let unfinished = false, measured = false;
    setPending({ turnId, question, status: "Thinking…" }); setLive(seed); setAnnouncement("");
    try {
      const outcome = await followTurn({ call: (op, params) => api.call(op, params), turnId, signal: mine.abort.signal, onFrame: frame => {
        if (!own()) return;
        if ("context" in frame) { measured = true; setContextFigure(frame.context); return; }
        if ("status" in frame) setPending(p => p && { ...p, status: frame.status });
        if ("reset" in frame) forgetReveal(`${turnId}:a`);
        setLive(items => reduceItems(items, frame, turnId));
      } });
      if (!own() || !outcome) return;
      const turn = outcome.turn;
      if (turn) setTurns(t => t.some(x => x.id === turn.id) ? t.map(x => x.id === turn.id ? turn : x) : [...t, turn]);
      if (outcome.settled) {
        const turn = outcome.turn;
        setAnnouncement((turn.state === "done" ? turn.answer : stateLine(turn.state, turn.error)) ?? "");
        turnEnded(chat, turn.state);
        // Without a live figure (polled, or none reported after an automatic summary) the stored one may have changed.
        if (!measured && chat && context?.state.features?.ops?.has("assistant.summarise")) void api.call<Conversation>("assistant.conversation", { id: chat }).then(c => { if (conversationRef.current === chat && !loadRef.current && !follower.current) setContextFigure(c.context ?? null); }, () => undefined);
      } else {
        // What was shown of it stays, at least the question, so it does not look as if it was never asked.
        unfinished = true;
        setLive(items => items.some(i => i.kind === "question") ? items : [{ id: `${turnId}:q`, turnId, kind: "question", seq: 0, rev: 0, text: question }, ...items]);
        stalled.current = { turnId, question, chat }; setNotice(`The assistant is still working. ${onPageRef.current ? "Choose this chat again" : "Reopen the sheet"} to follow it.`);
      }
    } catch (error) { if (own()) setNotice(failure(error)); }
    finally { if (own()) { follower.current = null; setPending(null); if (!unfinished) setLive([]); void refresh(); listChats(); } }
  }, [api, refresh, turnEnded]);
  const trackRef = useRef(track); trackRef.current = track;

  const send = useCallback(async (question: string, o: SendOptions = {}): Promise<Sent> => {
    const asked = question.trim();
    if (!asked || ((follower.current || asking.current || loadRef.current || movedRef.current) && !o.newConversation) || !api || !context?.state.connected || !status?.available) return { sent: false };
    if (o.newConversation) startConversation();
    const mine = ++epoch.current, from = conversationRef.current;
    asking.current = mine;
    setNotice(null);
    if (summaryRef.current && summaryRef.current.state !== "running") changeSummary(null);
    const pills = o.mentions ?? (o.draft === undefined ? [] : pillsOf(from));
    if (o.draft !== undefined) { setDraft(from, ""); setPills(from, []); endDraft(); }
    setPending({ turnId: null, question: asked, status: "Thinking…" }); setLive([]); setSent(n => n + 1);
    const seedFrom = from ? undefined : seedRef.current?.from ?? undefined;
    try {
      const started = await api.call<{ conversationId: string; turnId: string }>("assistant.ask", { ...(seedFrom ? { seedFrom } : {}), ...(o.newConversation ? {} : { conversationId: o.conversationId ?? conversationId }), text: asked, scope: o.scope ?? scope, ...(pills.length ? { mentions: pills.map(toMention) } : {}), requestId: o.requestId ?? requestId() });
      if (asking.current === mine) asking.current = 0;
      o.onAccepted?.();
      patchChat(started.conversationId, () => ({ hold: null }));
      // The conversation changed while the service took the question: that turn is not this screen's to follow.
      if (epoch.current !== mine) {
        listChats();
        // Left and opened again meanwhile: it is the chat on screen after all.
        if (conversationRef.current === started.conversationId && !loadRef.current) { if (!follower.current) await track(started.turnId, asked, [], started.conversationId); }
        else left.current[started.conversationId] = { turnId: started.turnId, question: asked };
        return { sent: true };
      }
      changeSeed(null);
      for (const item of earlyRef.current) enqueue(started.conversationId, item.id, item.text, item.scope, item.mentions);
      changeEarly([]);
      if (!from) adoptDraft(started.conversationId);
      conversationRef.current = started.conversationId; setConversationId(started.conversationId); listChats();
      await track(started.turnId, asked, [], started.conversationId);
      return { sent: true };
    } catch (error) {
      if (asking.current === mine) asking.current = 0;
      const draft = o.draft;
      // The question comes back to be sent again, unless the user has typed something else since.
      if (draft !== undefined) {
        // Its mentions come back with it, not with other text.
        setDraft(from, now => { if (!now) setPills(from, addPills(pills, pillsOf(from))); return now || draft; });
        if (conversationRef.current === from) typed(draft);
      }
      const message = failure(error);
      if (epoch.current !== mine) return { sent: false, error: message };
      // The chat to start from was deleted meanwhile: the next try starts without it, and says so.
      if (seedFrom && error instanceof ApiError && error.code === "not_found") changeSeed(seedRef.current && { ...seedRef.current, from: null });
      // A failed ask pauses the queue, or leaves it paused as it was.
      patchChat(o.conversationId ?? conversationId, now => ({ hold: now.hold ?? { kind: "failed", itemId: null, error: message } }));
      setNotice(message);
      setPending(null); setLive([]); void refresh();
      return { sent: false, error: message };
    }
  }, [api, conversationId, scope, refresh, status?.available, context?.state.connected, track, startConversation, patchChat, typed, endDraft, changeEarly, changeSeed, changeSummary, setDraft, setPills, pillsOf, adoptDraft]);

  const stop = () => {
    const turnId = follower.current?.turnId;
    if (!turnId) return;
    // The user chose to stop: what is queued does not go out on its own after this.
    const chat = conversationRef.current, held: Hold = { kind: "stopped" };
    patchChat(chat, () => ({ hold: held }));
    // A turn that had already ended was not stopped by this: nothing is held for it. A hold set since is not this one's to clear.
    void api?.call<{ cancelled?: boolean }>("assistant.cancel", { turnId }).then(result => {
      if (result?.cancelled === false) patchChat(chat, now => now.hold === held ? { hold: null } : {});
    }).catch(() => undefined);
  };
  const refreshRef = useRef(refresh); refreshRef.current = refresh;
  const sendRef = useRef(send); sendRef.current = send;
  const stopRef = useRef(stop); stopRef.current = stop;
  const focusComposer = () => surface.current?.querySelector<HTMLElement>("#assistant-draft")?.focus({ preventScroll: true });

  /** Types into the queue instead of asking: the chat on screen keeps it until its turn ends. */
  const queueUp = (value: string) => {
    const asked = value.trim(), chat = conversationRef.current;
    if (!asked || loadRef.current) return;
    const pills = pillsOf(chat);
    if (!chat) {
      if (earlyRef.current.length >= QUEUE_LIMIT) { setQueueNote(QUEUE_FULL); return; }
      changeEarly([...earlyRef.current, { id: requestId(), text: asked, scope, ...(pills.length ? { mentions: pills } : {}) }]);
    } else if (!enqueue(chat, requestId(), asked, scope, pills)) { setQueueNote(QUEUE_FULL); return; }
    // Nothing is being answered, only summarised: the queue goes on when that is done. With nothing held before it, this is the next question.
    if (chat && summaryRef.current?.state === "running" && !pending) patchChat(chat, now => ({ armed: true, hold: listQueue(chat).length === 1 ? null : now.hold }));
    setQueueNote(null); setDraft(chat, ""); setPills(chat, []); endDraft(); if (chat) setFollowUps(listQueue(chat));
    setAnnouncement(`Queued: ${asked}`);
  };
  const unqueue = (item: QueuedFollowUp) => {
    const chat = conversationRef.current;
    if (chat) { removeQueued(chat, item.id); setFollowUps(listQueue(chat)); }
    changeEarly(earlyRef.current.filter(i => i.id !== item.id)); setQueueNote(null);
    setAnnouncement("Removed the queued follow-up."); focusComposer();
  };
  /**
   * Asks one queued follow-up in its own chat. `stopFirst` is "Send now": the running answer is cancelled and the ask waits
   * until it has settled, since the service takes one question at a time. The item leaves the queue only once the service
   * has taken it, and it is asked under its own id, so a second try after a lost reply is the same question.
   */
  const sendQueued = async (item: QueuedFollowUp, stopFirst = false) => {
    const chat = conversationRef.current;
    if (claim.current || !chat || loadRef.current) return;
    claim.current = item.id; setClaiming(item.id); patchChat(chat, () => ({ armed: false }));
    const release = () => { if (claim.current === item.id) { claim.current = null; setClaiming(null); } };
    try {
      const started = epoch.current;
      if (stopFirst) {
        // A question still on its way has no turn to stop yet: cancel it as soon as its id is known.
        let cancelled = false;
        while ((follower.current || asking.current) && epoch.current === started) {
          if (!cancelled && follower.current) { cancelled = true; stopRef.current(); }
          await new Promise(resolve => setTimeout(resolve, 25));
        }
        if (epoch.current !== started || conversationRef.current !== chat) return;
      }
      // Written before the ask leaves: if the page goes away now, the item says it may already have been sent.
      markQueued(chat, item.id, true);
      const result = await sendRef.current(item.text, { conversationId: chat, requestId: item.id, scope: item.scope, mentions: item.mentions ?? [], onAccepted: () => {
        removeQueued(chat, item.id); release(); patchChat(chat, () => ({ armed: false }));
        if (conversationRef.current === chat) setFollowUps(listQueue(chat));
      } });
      if (!result.sent) {
        markQueued(chat, item.id, false);
        // The one that failed is first again, with its error on it, and the queue waits.
        if (result.error) { toHead(chat, item.id); patchChat(chat, () => ({ hold: { kind: "failed", itemId: item.id, error: result.error! } })); }
        if (conversationRef.current === chat) setFollowUps(listQueue(chat));
      }
    } finally { release(); }
  };
  const sendQueuedRef = useRef(sendQueued); sendQueuedRef.current = sendQueued;
  // The shortcut and the entry are live as soon as the launcher is drawn: a deferred effect would leave a window in which a key press is lost.
  useLayoutEffect(() => assistantEntry.listen(request => {
    toggle(true);
    if (request.text) void sendRef.current(request.text, { newConversation: request.newConversation });
    // The settings may have just been changed.
    else if (request.newConversation) { startConversation(); void refreshRef.current(); }
  }), [startConversation]);
  useLayoutEffect(() => {
    const offs = [keys.register({ keys: "Ctrl-j", label: "Ask pacer", scope: "global", allowInControl: false, run: () => toggle() }),
      // Not on narrow screens, where the sheet already fills the window.
      ...(narrow ? [] : [keys.register(assistantSizeShortcut(() => toggleSize()))])];
    // The key registry ignores the Command key, so ⌘J is handled here.
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && open && !event.defaultPrevented && !document.querySelector("dialog[open]")) { event.preventDefault(); escape(); return; }
      if (event.metaKey && !event.ctrlKey && !event.altKey && !event.shiftKey && event.key.toLowerCase() === "j" && !event.defaultPrevented) { event.preventDefault(); toggle(); }
    };
    window.addEventListener("keydown", onKey);
    return () => { offs.forEach(off => off()); window.removeEventListener("keydown", onKey); };
  }, [toggle, toggleSize, escape, open, narrow]);

  const available = status?.available === true;
  const setup = status?.configured === false;
  const placed = useRef(false);
  useEffect(() => {
    if (!open && !onPage) { placed.current = false; return; }
    // Status may arrive after opening. Focus a usable target for each state, after the sheet's own open effect.
    let release = () => {};
    const frame = requestAnimationFrame(() => {
      // A later change of status takes focus from nobody who is on the page or in the middle of a draft.
      const active = document.activeElement, first = !placed.current;
      if (!first && active && active !== document.body && (!surface.current?.contains(active) || (active instanceof HTMLInputElement && active.id === "assistant-draft" && !!active.value))) return;
      const selector = setup ? "[data-assistant-setup]" : available ? '[data-autofocus]' : '[data-assistant-refusal]';
      const target = surface.current?.querySelector<HTMLElement>(selector);
      target?.focus({ preventScroll: true });
      // A status that arrived since this effect ran may have taken the target away or left it disabled: the next one still counts as the first.
      if (!target || document.activeElement !== target) return;
      if (setup || available) { placed.current = true; return; }
      // The notice only holds focus until the status is in, unless the reader presses something or moves to the page first.
      // The page restoring its own focus as it loads is not the reader.
      const types = ["keydown", "pointerdown", "focusin"] as const;
      const theirs = (event: Event) => { if (event.type === "focusin" && (pageFocus.restoring || surface.current?.contains(event.target as Node))) return; placed.current = true; release(); };
      release = () => { for (const type of types) window.removeEventListener(type, theirs, true); };
      for (const type of types) window.addEventListener(type, theirs, true);
    });
    return () => { cancelAnimationFrame(frame); release(); };
  }, [open, onPage, setup, available]);
  const onNewTaskRef = useRef(onNewTask); onNewTaskRef.current = onNewTask;
  // The service pushes live updates that re-render the whole app; rebuild (and re-parse) the conversation only when it changes.
  const liveTurnId = pending ? pending.turnId ?? "pending" : null;
  const rows = useMemo(() => {
    const next: Row[] = rowsFor(turns, live);
    // Until the stream's snapshot brings the question, show the one just sent.
    if (pending && !live.some(i => i.kind === "question") && !turns.some(t => t.id === liveTurnId)) next.push({ kind: "question", item: { id: "pending:q", turnId: liveTurnId!, kind: "question", seq: 0, rev: 0, text: pending.question } });
    return next;
  }, [turns, live, pending?.question, liveTurnId]);
  // A failed card the user chose to try again is a proposal once more, until it is settled again.
  const [reopened, setReopened] = useState<string[]>([]);
  const tryAgain = useCallback((card: ActionCard) => setReopened(ids => ids.includes(card.id) ? ids : [...ids, card.id]), []);
  const onTryAgain = useCallback((card: ActionCard) => { setAside(ids => ids.filter(id => id !== card.id)); tryAgain(card); }, [tryAgain]);
  // Proposals still waiting for an answer, oldest first. Link cards are not proposals. A card is readable here only once
  // its turn is in `turns`, which a running turn is not until it ends.
  const proposals = useMemo(() => turns.flatMap(turn => turn.cards.filter(card => card.op !== "navigate" && (card.state === "pending" || card.state === "stale" || (card.state === "failed" && reopened.includes(card.id)))).map(card => ({ turn, card }))), [turns, reopened]);
  // "Reply instead" sets a card aside for this session only; it stays pending on the service.
  const [aside, setAside] = useState<string[]>([]);
  const [edits, setEdits] = useState<Record<string, Record<string, string>>>({});
  const queue = proposals.filter(p => !aside.includes(p.card.id));
  // While a turn runs the composer stays, so Stop is always reachable; the prompt takes over when it ends. It does not
  // take over from a draft being typed: the keys would go elsewhere. It waits behind the same button as one set aside.
  const asks = pending ? undefined : queue[0];
  const current = drafting ? undefined : asks;
  const deferred = asks && drafting ? queue.length : 0;
  const waiting = proposals.length - queue.length + deferred;
  const settle = (turnId: string, card: ActionCard, state: ActionCard["state"], result?: string) => {
    setTurns(all => all.map(t => t.id !== turnId ? t : { ...t, cards: t.cards.map(c => {
      if (c.id !== card.id) return c;
      const { result: _old, decidedAt: _at, ...rest } = c;
      // The time is the service's; until the turn is read again the receipt uses this one, which is the same moment to the second.
      return { ...rest, state, ...(result === undefined ? {} : { result }), ...(state === "stale" ? {} : { decidedAt: Math.floor(Date.now() / 1000) }) };
    }) }));
    // A card the user has answered no longer needs its edits or its place in the queue, and a failed one keeps its edits for a second try. A stale one is still open.
    if (state === "done" || state === "dismissed") setEdits(all => { const { [card.id]: _gone, ...rest } = all; return rest; });
    if (state !== "stale") { setAside(ids => ids.filter(id => id !== card.id)); setReopened(ids => ids.filter(id => id !== card.id)); }
    // Said once through the announcer; a stale card announces itself through its own status line.
    if (state === "done") setAnnouncement(`${card.title} done.`);
    else if (state === "failed") setAnnouncement(`${card.title} failed. ${result ?? ""}`.trim());
    else if (state === "dismissed") setAnnouncement(`You dismissed: ${cardLabel(card)}.`);
  };
  const waitingItems = early.length ? early : followUps;
  const shown = useRef<string | undefined>(undefined);
  const currentId = current?.card.id;
  useEffect(() => {
    // The prompt takes focus itself, never its buttons: a key the user was typing must not confirm anything. When it
    // goes, focus returns to the composer. Focus is moved only from inside the sheet; elsewhere the proposal is announced.
    if (!active) return;
    const before = shown.current; shown.current = currentId;
    const focus = document.activeElement;
    // Also when the control that had focus in the sheet went away (Stop, a suggestion, a queued card).
    if (before === currentId && !(focus === document.body && inSheet.current)) return;
    // Someone in the chat list (finding or choosing a chat) is left there.
    if (focus && focus !== document.body && (!surface.current?.contains(focus) || focus.closest("[data-assistant-chats]"))) { if (currentId) setAnnouncement(`pacer needs your answer: ${current!.card.title}`); return; }
    surface.current?.querySelector<HTMLElement>(currentId ? "[data-assistant-prompt]" : "[data-autofocus]")?.focus({ preventScroll: true });
  }, [currentId, active, !!pending, available, waitingItems.length]);
  const deferredId = deferred ? asks!.card.id : undefined;
  useEffect(() => { if (active && deferredId) setAnnouncement(said => `${said ? `${said} ` : ""}pacer needs your answer: ${asks!.card.title}`); }, [deferredId, active]);
  // The queue sends when a turn this page followed has ended, nothing is paused, and no proposal holds the composer slot
  // (a proposal the user set aside with "Reply instead" does not). `claim` keeps this from running twice for one item.
  useEffect(() => {
    // Read fresh: this runs after a render, and what the last render saw may be older than a failure or a stop.
    const chat = conversationRef.current, now = chat ? chatRef.current[chat] : undefined;
    if (!chat || loadRef.current || movedRef.current || !now?.armed || now.hold || pending || asks || summaryRef.current?.state === "running" || !available || !connected || claim.current) return;
    const head = listQueue(chat)[0];
    // An item marked as sending may already have been taken (the page reloaded mid-ask): only "Send now" asks it again.
    if (head && !head.sending) void sendQueuedRef.current(head);
  }, [armed, hold, pending, asks, followUps, available, connected, chatLoad, claiming, moved, summarising]);
  const hasCard = proposals.length > 0;
  const queueHold: QueueHold = hold ?? (early.length && !pending ? { kind: "failed", itemId: null, error: "" } : null) ?? (asks ? { kind: "proposal" } : moved ? { kind: "moved" } : connected && !available ? { kind: "unavailable" } : summarising && !pending ? { kind: "summary" } : pending || armed ? { kind: "turn" } : !connected ? { kind: "offline" } : { kind: "idle" });
  const sendBlocked = moved ? "This chat runs on another agent." : chatLoad ? "This chat is still loading." : !connected ? "Reconnecting… Send when pacer reconnects." : !available ? "The assistant is unavailable." : early.length ? pending ? "Your first question is being sent." : "Send your first question again first." : claiming ? "Another follow-up is being sent." : summarising ? "pacer is summarising a chat." : undefined;
  return {
    api, layer, surface, onPage, preferences, status, available, setup, connected, refresh,
    open, toggle, close, escape, sent, announcement, notice,
    /** The size the sheet opens at, and whether the full view is on screen (never on narrow screens, where the sheet fills the window). */
    expanded, full: open && expanded && !narrow, expand, collapse, toggleSize,
    /** The full view's panels, as the user left them. */
    panels: { chats: view.chats, details: view.details, set: (patch: { chats?: boolean; details?: boolean }) => assistantView.set(patch) },
    chats: { ...chats, list: listChats }, conversationId, chatLoad, openChat, startConversation, forking, forkError,
    /** "New chat" from the list: an empty conversation, with the composer ready. */
    newChat: () => { startConversation(); endDraft(); requestAnimationFrame(focusEntry); }, focusEntry: () => { requestAnimationFrame(focusEntry); },
    /** Offered only where the service can do it. */
    fork: conversationId && !chatLoad && context?.state.features?.ops?.has("assistant.fork") ? fork : null,
    title, place, moved, seed, startHere,
    /** The chat on screen, when a summary of it can start the next one. */
    leaving: conversationId && turns.length && !chatLoad && context?.state.features?.ops?.has("assistant.summarise") ? { id: conversationId, title } : null,
    rows, turns, liveTurnId, pending, onTryAgain, contextFigure,
    /** A question typed now waits in the chat's queue. */
    queues: !!pending || (summarising && !!conversationId),
    summarise, summariseBlocked, summarising, /** The summary asked for in the chat on screen, in words. */ summary: summary && summary.chat === conversationId ? summary : null,
    /** The list of chats: the menu's, or in the full view that of the frame's left panel while it is open. */
    openChats: () => { const at = surface.current?.querySelector<HTMLElement>(".pc-assistant-chat-panel input") || surface.current?.querySelector<HTMLElement>('.pc-assistant-chats > button[aria-expanded="false"]'); if (at instanceof HTMLInputElement) at.focus(); else at?.click(); },
    mentions, setMentions: (next: Pill[]) => { const pills = addPills([], next); setPills(conversationId, pills); typed(text || (pills.length ? "@" : "")); }, scope, snapshot: context?.state.snapshot,
    text, /** The same, read at once: in the full view the field can be drawn before this engine has caught up with a key. */ textNow: () => workspaceManager.get(draftKey, draftField(conversationId), ""), write: (value: string) => { setDraft(conversationId, value); typed(value || (pillsOf(conversationId).length ? "@" : "")); }, drafting, send, stop, queueUp,
    choices, scopeValue, setScopeValue, scopeButton,
    proposal: current ? { ...current, position: queue.indexOf(current) + 1, total: queue.length } : null, hasCard, waiting,
    /** Brings back the proposals of this chat that were set aside or held for a draft. */
    showWaiting: () => { endDraft(); setAside(ids => ids.filter(id => !proposals.some(p => p.card.id === id))); },
    setAside: (id: string) => setAside(ids => [...ids, id]), edits, editCard: (id: string, name: string, value: string) => setEdits(all => ({ ...all, [id]: { ...all[id], [name]: value } })), settle,
    /** Reads a chat again after one of its cards was redrawn. */
    reload: async (id: string) => {
      const c = await api!.call<{ turns: TurnView[] }>("assistant.conversation", { id });
      if (conversationRef.current === id && !loadRef.current) setTurns(c.turns.filter(t => t.state !== "running"));
    },
    executors: context?.state.snapshot?.executors,
    onNewTask: (goal: string, repo: string) => { saveDraft(goal, repo); onNewTaskRef.current(); },
    waitingItems, queueHold, claiming, sendBlocked, queueNote, unqueue, sendNow: (item: QueuedFollowUp) => { void sendQueued(item, true); focusComposer(); },
  };
}
export type Assistant = ReturnType<typeof useAssistant>;

/** A New task card carries its request to the composer through the composer's own saved draft. */
function saveDraft(goal: string, repo: string): void {
  try {
    const key = "pacer.delegate.v2", saved = JSON.parse(localStorage.getItem(key) ?? "{}") as Record<string, unknown>;
    localStorage.setItem(key, JSON.stringify({ ...saved, goal, ...(repo ? { repo } : {}) }));
  } catch { /* the composer opens empty */ }
}
