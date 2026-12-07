import { useWorkspaceKey, useWorkspaceState, useViewActive } from '../../workspace/state';
import { agentKey, markAgent } from "../../../../src/view-model/agents";
import { useCallback, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import type { JournalItem } from "../../../../src/assistant/journal";
import type { ActionCard, AssistantScope, TurnView } from "../../../../src/assistant/types";
import { ApiError } from "../../data/api";
import { keys } from "../../keys/instance";
import { AuroraAvatar, AuroraLauncher, AuroraSheet } from "../../ds/AuroraSheet";
import { Alert } from "../../ds/Alert";
import { Button, IconButton } from "../../ds/Button";
import { ChoicePicker } from "../../ds/ChoicePicker";
import { Disclosure, TextInput } from "../../ds/Controls";
import { DensityContext } from "../../ds/Density";
import { useDialogs } from "../../ds/useDialogs";
import { useTaskContext, TaskContext } from "../../screens/task-shared";
import { AgentMark } from "../../ds/AgentMark";
import { askModeCheckCopy, assistantCliName, executorSetupToolsCopy, isAskModeCheckReason, type AssistantCli } from "../../../../src/view-model/copy";
import { usageView } from "../../../../src/view-model/usage";
import { assistantPreferences, watchAssistantPreferences, assistantEntry } from "../assistant-entry";
import { pageFocus } from "../../workspace/activation";
import { ComposerMenu } from "./ComposerMenu";
import { ProposalPrompt } from "./ProposalPrompt";
import { QueueCards, type QueueHold } from "./QueueCard";
import { QUEUE_FULL, QUEUE_LIMIT, enqueue, list as listQueue, mark as markQueued, remove as removeQueued, toHead, type QueuedFollowUp } from "./queue";
import { Transcript } from "./Transcript";
import { confirmExecutorTrust } from "./executor-trust";
import { cardLabel, type ScopeChoice, type StreamFrame, defaultScope, reduceItems, requestId, rowsFor, scopeChoices, stateLine, type Row } from "./model";
import { followTurn } from "./follow";
import { useDrafting, useSheetKeys } from "./composing";

interface Status { available: boolean; configured: boolean; account?: string; cli?: AssistantCli; reason?: string; hint?: string }
/** Why queued follow-ups are not sending: the user stopped the answer, it did not finish, or the last ask failed. A question the service takes clears it. */
type Hold = { kind: "stopped" } | { kind: "unfinished" } | { kind: "failed"; /** The queued item that was refused, or null for a typed question. */ itemId: string | null; error: string };
/** What `send` reports: whether the service took the question, and why not when an ask failed. */
interface Sent { sent: boolean; error?: string }
interface SendOptions { scope?: AssistantScope; newConversation?: boolean; conversationId?: string; requestId?: string; /** The composer's text, when it is what is being asked: it leaves the field at once and comes back if the ask fails. */ draft?: string; onAccepted?: () => void }

/** The turn being followed. `turnId` is null until the service has accepted the question. */
interface Pending { turnId: string | null; question: string; status: string }

const SUGGESTIONS = ["What needs me today?", "Summarise today’s dispatch", "How much of my week is left?"];
const isMac = () => typeof navigator !== "undefined" && /Mac/i.test(navigator.platform);

export default function AssistantHost({ route, narrow, repo, repoLabel, onNewTask }: {
  route: { name: string; id?: string }; narrow: boolean; repo: string | null; repoLabel: string | null; onNewTask: () => void;
}) {
  const context = useTaskContext();
  const api = context?.api;
  const layer = useRef<HTMLDivElement>(null);
  const [preferences, setPreferences] = useState(assistantPreferences);
  useEffect(() => watchAssistantPreferences(() => setPreferences(assistantPreferences())), []);
  const [status, setStatus] = useState<Status | null>(null);
  const [open, setOpen] = useState(false);
  const [turns, setTurns] = useState<TurnView[]>([]);
  const [conversationId, setConversationId] = useState<string | undefined>();
  const [pending, setPending] = useState<Pending | null>(null);
  // The journal items streamed for the turn being followed; they join `turns` rows until the turn is read from the service.
  const [live, setLive] = useState<JournalItem[]>([]);
  const [text, setText] = useWorkspaceState(useWorkspaceKey(undefined, "assistant"), "draft:assistant", "");
  const setTextRef = useRef(setText); setTextRef.current = setText;
  const { drafting, typed, end: endDraft } = useDrafting(open);
  const inSheet = useSheetKeys(layer, open);
  const [notice, setNotice] = useState<string | null>(null);
  const [scopeValue, setScopeValue] = useState("dispatch");
  const [maximized, setMaximized] = useState(false);
  // Counts questions sent, so the log returns to the newest message even when the reader had scrolled up.
  const [sent, setSent] = useState(0);
  const scopeButton = useRef<HTMLButtonElement>(null), loaded = useRef(false);
  // The one turn being followed. Replacing or dropping it detaches the old follower, which writes nothing more; the turn keeps running on the service.
  const follower = useRef<{ turnId: string; abort: AbortController } | null>(null);
  // Bumped whenever the conversation changes or a question is sent, so a slower request started earlier lands nowhere.
  const epoch = useRef(0);
  // A turn left running by the poll limit or a lost connection. Reopening the sheet, or reconnecting, follows it again.
  const stalled = useRef<{ turnId: string; question: string; chat?: string } | null>(null);
  const conversationRef = useRef<string | undefined>(undefined); conversationRef.current = conversationId;
  // Follow-ups typed while a turn runs, of the chat on screen. Storage holds every chat's; a chat only ever sends its own.
  const [followUps, setFollowUps] = useState<QueuedFollowUp[]>([]);
  // Follow-ups typed while a new chat's first question is on its way: they join its queue once the service has named the chat.
  const [early, setEarly] = useState<QueuedFollowUp[]>([]);
  const earlyRef = useRef(early);
  const changeEarly = useCallback((items: QueuedFollowUp[]) => { earlyRef.current = items; setEarly(items); }, []);
  // What holds the queue, and whether a turn of the chat has ended: kept for one chat, so another chat never inherits either.
  // `armed` is true once a turn followed by this page has ended: only then may the queue send by itself. A reloaded page waits for that or for "Send now".
  const [chatState, setChatState] = useState<{ chat?: string; hold: Hold | null; armed: boolean }>({ hold: null, armed: false });
  // Mirrored in a ref so the code that sends reads what was just decided, not the last render's copy.
  const chatRef = useRef(chatState);
  const patchChat = useCallback((chat: string | undefined, patch: (now: { hold: Hold | null; armed: boolean }) => Partial<{ hold: Hold | null; armed: boolean }>) => {
    if (!chat) return;
    const state = chatRef.current, now = state.chat === chat ? state : { chat, hold: null, armed: false };
    chatRef.current = { ...now, ...patch(now), chat };
    setChatState(chatRef.current);
  }, []);
  // The follow-up being sent (for the cards), beside `claim`, which is read synchronously.
  const [claiming, setClaiming] = useState<string | null>(null);
  const [queueNote, setQueueNote] = useState<string | null>(null);
  // The follow-up being sent, so a re-render, a reconnect or "Send now" racing the end of the turn cannot send it twice.
  const claim = useRef<string | null>(null);
  // A question is on its way to the service and its turn is not followed yet.
  const asking = useRef(false);
  const hold = chatState.chat === conversationId ? chatState.hold : null, armed = chatState.chat === conversationId && chatState.armed;
  // What a screen reader is told, once, when a turn finishes (the log itself announces nothing from a turn).
  const [announcement, setAnnouncement] = useState("");
  const taskId = route.name === "sessions" && route.id ? route.id : null;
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
  const toggle = useCallback((next?: boolean) => setOpen(o => next ?? !o), []);
  useEffect(() => {
    if (!open) return;
    void refresh();
    setScopeValue(previous => defaultScope(choices, previous));
    resumeStalled();
    if (loaded.current || !api) return;
    loaded.current = true;
    // History is kept in the service, so every window shows the same conversation.
    const started = epoch.current;
    void api.call<{ conversations: { id: string }[] }>("assistant.conversations", { limit: 1 }).then(async list => {
      const id = list.conversations[0]?.id;
      if (!id) return;
      const conversation = await api.call<{ turns: TurnView[] }>("assistant.conversation", { id });
      // The reader already sent a question or changed conversation while this loaded: it is no longer theirs to show.
      if (epoch.current !== started) return;
      setConversationId(id); setTurns(conversation.turns.filter(t => t.state !== "running"));
      // A turn still running in this conversation (another window, or before a reload) is followed, not hidden.
      const running = conversation.turns[conversation.turns.length - 1];
      if (running?.state === "running") void trackRef.current(running.id, running.question, running.items, id);
    }).catch(() => undefined);
  }, [open]);

  const connected = !!context?.state.connected;
  useEffect(() => { if (open && connected) resumeStalled(); }, [connected]);
  const failure = (error: unknown) => error instanceof ApiError ? (error.hint ? `${error.message} ${error.hint}` : error.message) : "The assistant could not be reached. Try again.";
  /** Stops following the turn, if any, and forgets what it showed. The turn is left running on the service. */
  const detach = useCallback(() => {
    epoch.current++; stalled.current = null;
    follower.current?.abort.abort(); follower.current = null;
    setPending(null); setLive([]);
  }, []);
  const startConversation = useCallback(() => {
    // Text queued for a chat that has no name yet goes back to the composer: it is neither lost nor asked in the new chat.
    const unsent = earlyRef.current.map(i => i.text).join(" ");
    if (unsent) { changeEarly([]); setTextRef.current(now => now ? `${now} ${unsent}` : unsent); }
    detach(); setTurns([]); setConversationId(undefined); setNotice(null); setQueueNote(null);
  }, [detach, changeEarly]);
  useEffect(() => { setFollowUps(conversationId ? listQueue(conversationId) : []); }, [conversationId]);
  // Unmounting also bumps the epoch, so a fetch or question still in flight cannot start a follower afterwards.
  useEffect(() => () => { epoch.current++; stalled.current = null; follower.current?.abort.abort(); follower.current = null; }, []);

  /** Follows one turn to its end and then reads it from the service. One follower at a time, and only for the conversation on screen. */
  const track = useCallback(async (turnId: string, question: string, seed: JournalItem[] = [], chat?: string) => {
    if (!api || follower.current?.turnId === turnId) return;
    follower.current?.abort.abort();
    const mine = { turnId, abort: new AbortController() };
    follower.current = mine;
    const own = () => follower.current === mine;
    let unfinished = false;
    setPending({ turnId, question, status: "Thinking…" }); setLive(seed); setAnnouncement("");
    try {
      const outcome = await followTurn({ call: (op, params) => api.call(op, params), turnId, signal: mine.abort.signal, onFrame: frame => {
        if (!own()) return;
        if ("status" in frame) setPending(p => p && { ...p, status: frame.status });
        setLive(items => reduceItems(items, frame, turnId));
      } });
      if (!own() || !outcome) return;
      const turn = outcome.turn;
      if (turn) setTurns(t => t.some(x => x.id === turn.id) ? t.map(x => x.id === turn.id ? turn : x) : [...t, turn]);
      if (outcome.settled) {
        const turn = outcome.turn;
        setAnnouncement((turn.state === "done" ? turn.answer : stateLine(turn.state, turn.error)) ?? "");
        // Only a finished answer sends the queue on; one the user stopped or that failed leaves it paused.
        patchChat(chat, now => ({ armed: true, hold: turn.state === "cancelled" ? { kind: "stopped" } : now.hold ?? (turn.state === "error" || turn.state === "refused" ? { kind: "unfinished" } : null) }));
      } else {
        // What was shown of it stays, at least the question, so it does not look as if it was never asked.
        unfinished = true;
        setLive(items => items.some(i => i.kind === "question") ? items : [{ id: `${turnId}:q`, turnId, kind: "question", seq: 0, rev: 0, text: question }, ...items]);
        stalled.current = { turnId, question, chat }; setNotice("The assistant is still working. Reopen the sheet to follow it.");
      }
    } catch (error) { if (own()) setNotice(failure(error)); }
    finally { if (own()) { follower.current = null; setPending(null); if (!unfinished) setLive([]); void refresh(); } }
  }, [api, refresh, patchChat]);
  const trackRef = useRef(track); trackRef.current = track;

  const send = useCallback(async (question: string, o: SendOptions = {}): Promise<Sent> => {
    const asked = question.trim();
    if (!asked || ((follower.current || asking.current) && !o.newConversation) || !api || !context?.state.connected || !status?.available) return { sent: false };
    if (o.newConversation) startConversation();
    const mine = ++epoch.current;
    asking.current = true;
    setNotice(null);
    if (o.draft !== undefined) { setTextRef.current(""); endDraft(); }
    setPending({ turnId: null, question: asked, status: "Thinking…" }); setLive([]); setSent(n => n + 1);
    try {
      const started = await api.call<{ conversationId: string; turnId: string }>("assistant.ask", { ...(o.newConversation ? {} : { conversationId: o.conversationId ?? conversationId }), text: asked, scope: o.scope ?? scope, requestId: o.requestId ?? requestId() });
      asking.current = false;
      o.onAccepted?.();
      // The conversation changed while the service took the question: that turn is not this screen's to follow.
      if (epoch.current !== mine) return { sent: true };
      for (const item of earlyRef.current) enqueue(started.conversationId, item.id, item.text, item.scope);
      changeEarly([]);
      setConversationId(started.conversationId);
      patchChat(started.conversationId, () => ({ hold: null }));
      await track(started.turnId, asked, [], started.conversationId);
      return { sent: true };
    } catch (error) {
      asking.current = false;
      const draft = o.draft;
      // The question comes back to be sent again, unless the user has typed something else since.
      if (draft !== undefined) { setTextRef.current(now => now || draft); typed(draft); }
      if (epoch.current !== mine) return { sent: false };
      const message = failure(error);
      // A failed ask pauses the queue, or leaves it paused as it was.
      patchChat(o.conversationId ?? conversationId, now => ({ hold: now.hold ?? { kind: "failed", itemId: null, error: message } }));
      setNotice(message);
      setPending(null); setLive([]); void refresh();
      return { sent: false, error: message };
    }
  }, [api, conversationId, scope, refresh, status?.available, context?.state.connected, track, startConversation, patchChat, typed, endDraft, changeEarly]);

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
  const sendRef = useRef(send); sendRef.current = send;
  const stopRef = useRef(stop); stopRef.current = stop;
  const focusComposer = () => layer.current?.querySelector<HTMLElement>("#assistant-draft")?.focus({ preventScroll: true });

  /** Types into the queue instead of asking: the chat on screen keeps it until its turn ends. */
  const queueUp = (value: string) => {
    const asked = value.trim(), chat = conversationRef.current;
    if (!asked) return;
    if (!chat) {
      if (earlyRef.current.length >= QUEUE_LIMIT) { setQueueNote(QUEUE_FULL); return; }
      changeEarly([...earlyRef.current, { id: requestId(), text: asked, scope }]);
    } else if (!enqueue(chat, requestId(), asked, scope)) { setQueueNote(QUEUE_FULL); return; }
    setQueueNote(null); setText(""); endDraft(); if (chat) setFollowUps(listQueue(chat));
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
    if (claim.current || !chat) return;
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
      const result = await sendRef.current(item.text, { conversationId: chat, requestId: item.id, scope: item.scope, onAccepted: () => {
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
    setOpen(true);
    if (request.text) void sendRef.current(request.text, { newConversation: request.newConversation });
    else if (request.newConversation) startConversation();
  }), [startConversation]);
  useLayoutEffect(() => {
    const off = keys.register({ keys: "Ctrl-j", label: "Ask pacer", scope: "global", allowInControl: false, run: () => toggle() });
    // The key registry ignores the Command key, so ⌘J is handled here.
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && open && !event.defaultPrevented && !document.querySelector("dialog[open]")) { event.preventDefault(); setOpen(false); return; }
      if (event.metaKey && !event.ctrlKey && !event.altKey && event.key.toLowerCase() === "j" && !event.defaultPrevented) { event.preventDefault(); toggle(); }
    };
    window.addEventListener("keydown", onKey);
    return () => { off(); window.removeEventListener("keydown", onKey); };
  }, [toggle, open]);

  const available = status?.available === true;
  const setup = status?.configured === false;
  const placed = useRef(false);
  useEffect(() => {
    if (!open) { placed.current = false; return; }
    // Status may arrive after opening. Focus a usable target for each state, after the sheet's own open effect.
    let release = () => {};
    const frame = requestAnimationFrame(() => {
      // A later change of status takes focus from nobody who is on the page or in the middle of a draft.
      const active = document.activeElement, first = !placed.current;
      if (!first && active && active !== document.body && (!layer.current?.contains(active) || (active instanceof HTMLInputElement && active.id === "assistant-draft" && !!active.value))) return;
      const selector = setup ? "[data-assistant-setup]" : available ? '[data-autofocus]' : '[data-assistant-refusal]';
      const target = layer.current?.querySelector<HTMLElement>(selector);
      target?.focus({ preventScroll: true });
      // A status that arrived since this effect ran may have taken the target away or left it disabled: the next one still counts as the first.
      if (!target || document.activeElement !== target) return;
      if (setup || available) { placed.current = true; return; }
      // The notice only holds focus until the status is in, unless the reader presses something or moves to the page first.
      // The page restoring its own focus as it loads is not the reader.
      const types = ["keydown", "pointerdown", "focusin"] as const;
      const theirs = (event: Event) => { if (event.type === "focusin" && (pageFocus.restoring || layer.current?.contains(event.target as Node))) return; placed.current = true; release(); };
      release = () => { for (const type of types) window.removeEventListener(type, theirs, true); };
      for (const type of types) window.addEventListener(type, theirs, true);
    });
    return () => { cancelAnimationFrame(frame); release(); };
  }, [open, setup, available]);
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
  const conversation = useMemo(() => api ? <Transcript rows={rows} turns={turns} liveTurnId={liveTurnId} status={pending?.status ?? "Thinking…"} onTryAgain={onTryAgain} /> : null, [rows, turns, liveTurnId, pending?.status, api, onTryAgain]);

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
    if (!open) return;
    const before = shown.current; shown.current = currentId;
    const active = document.activeElement;
    // Also when the control that had focus in the sheet went away (Stop, a suggestion, a queued card).
    if (before === currentId && !(active === document.body && inSheet.current)) return;
    if (active && active !== document.body && !layer.current?.contains(active)) { if (currentId) setAnnouncement(`pacer needs your answer: ${current!.card.title}`); return; }
    layer.current?.querySelector<HTMLElement>(currentId ? "[data-assistant-prompt]" : "[data-autofocus]")?.focus({ preventScroll: true });
  }, [currentId, open, !!pending, available, waitingItems.length]);
  const deferredId = deferred ? asks!.card.id : undefined;
  useEffect(() => { if (open && deferredId) setAnnouncement(said => `${said ? `${said} ` : ""}pacer needs your answer: ${asks!.card.title}`); }, [deferredId, open]);
  // The queue sends when a turn this page followed has ended, nothing is paused, and no proposal holds the composer slot
  // (a proposal the user set aside with "Reply instead" does not). `claim` keeps this from running twice for one item.
  useEffect(() => {
    // Read fresh: this runs after a render, and what the last render saw may be older than a failure or a stop.
    const chat = conversationRef.current, now = chatRef.current;
    if (!chat || now.chat !== chat || !now.armed || now.hold || pending || asks || !available || !connected || claim.current) return;
    const head = listQueue(chat)[0];
    // An item marked as sending may already have been taken (the page reloaded mid-ask): only "Send now" asks it again.
    if (head && !head.sending) void sendQueuedRef.current(head);
  }, [armed, hold, pending, asks, followUps, available, connected]);
  if (!api) return null;
  const hasCard = proposals.length > 0;
  const queueHold: QueueHold = hold ?? (early.length && !pending ? { kind: "failed", itemId: null, error: "" } : null) ?? (asks ? { kind: "proposal" } : connected && !available ? { kind: "unavailable" } : pending || armed ? { kind: "turn" } : !connected ? { kind: "offline" } : { kind: "idle" });
  const queueView = <>
    <QueueCards items={waitingItems} hold={queueHold} sending={claiming} sendBlocked={!connected ? "Reconnecting… Send when pacer reconnects." : !available ? "The assistant is unavailable." : early.length ? pending ? "Your first question is being sent." : "Send your first question again first." : claiming ? "Another follow-up is being sent." : undefined}
      onSendNow={item => { void sendQueued(item, true); focusComposer(); }} onRemove={unqueue} />
    {queueNote && waitingItems.length > 0 && <p className="pc-assistant-queue__note" role="status">{queueNote}</p>}
  </>;
  const account = status?.account ?? "";
  const pickerOptions = choices.map(c => ({ value: c.value, label: account ? `${c.label} · ${account}` : c.label }));
  return <DensityContext.Provider value={narrow ? "touch" : "compact"}><div ref={layer} data-setup={setup ? "true" : "false"} data-available={available ? "true" : "false"} data-still={preferences.stillAurora ? "true" : "false"} className={narrow ? "pc-aurora-layer pc-aurora-layer--narrow" : "pc-aurora-layer"}><div className="pc-assistant-positioner">
    <AuroraSheet label="Assistant" autoScroll={available} followKey={sent} open={open} generating={!!pending} narrow={narrow} expanded={hasCard} maximized={maximized} onClose={() => toggle(false)}
      restoreFocus={() => layer.current?.querySelector<HTMLElement>(".pc-aurora-launcher")}
      covers={() => layer.current?.closest(".pc-work-wrap")?.querySelector<HTMLElement>(":scope > .pc-work")}
      // The launcher hides while the sheet is open, so the sheet carries its own close control.
      header={<>
        {!narrow && <IconButton icon={maximized ? "chevron-down" : "chevron-up"} size="sm" variant="quiet" aria-label={maximized ? "Restore assistant size" : "Expand assistant"} title={maximized ? "Restore size" : "Expand to full view"} onClick={() => setMaximized(m => !m)} />}
        <IconButton icon="close" size="sm" variant="quiet" aria-label="Close assistant" title={narrow ? undefined : `Close ${isMac() ? "⌘J" : "Ctrl J"}`} onClick={() => toggle(false)} />
      </>}
      messages={setup ? <AssistantSetup api={api} refresh={refresh} /> : <>
        {conversation}
        {notice && <Alert tone="error" title="The assistant could not answer">{notice}</Alert>}
        {!available && <div id="assistant-unavailable-reason" data-assistant-refusal tabIndex={-1}><Alert tone="warning" title={status ? "The assistant is unavailable" : "Connecting to the assistant"}>{status
          ? isAskModeCheckReason(status.reason)
            ? <><p>{askModeCheckCopy(status.reason, status.cli)}{status.hint ? ` ${status.hint}` : ""}</p>{status.reason && <Disclosure summary="Technical details"><code className="pc-code-wrap">{status.reason}</code></Disclosure>}</>
            : `${status.reason ?? "The assistant could not be reached."}${status.hint ? ` ${status.hint}` : ""}`
          : "Waiting for the service. Try reopening the sheet if this continues."}</Alert></div>}
      </>}
      suggestions={!pending && !current && available ? SUGGESTIONS.map(s => <Button key={s} size="sm" className="pc-aurora-chip" onClick={() => void send(s)}>{s}</Button>) : undefined}
      composer={!setup && <>{queueView}{current ? <ProposalPrompt key={current.card.id} card={current.card} position={queue.indexOf(current) + 1} total={queue.length}
        edits={edits[current.card.id] ?? {}} onEdit={(name, value) => setEdits(all => ({ ...all, [current.card.id]: { ...all[current.card.id], [name]: value } }))}
        call={(op, params) => api.call(op, params)}
        record={async (state, result) => { await api.call("assistant.card.record", { turnId: current.turn.id, cardId: current.card.id, state, ...(result ? { result } : {}) }); }}
        onRefresh={async () => {
          await api.call("assistant.card.refresh", { turnId: current.turn.id, cardId: current.card.id });
          const c = await api.call<{ turns: TurnView[] }>("assistant.conversation", { id: current.turn.conversationId });
          if (conversationRef.current === current.turn.conversationId) setTurns(c.turns.filter(t => t.state !== "running"));
        }}
        onNewTask={(goal, repo) => { saveDraft(goal, repo); onNewTaskRef.current(); }}
        settle={(state, result) => settle(current.turn.id, current.card, state, result)}
        onReply={() => setAside(ids => [...ids, current.card.id])} />
      : <>{waiting > 0 && <Button size="sm" variant="quiet" className="pc-assistant-waiting" onClick={() => { endDraft(); setAside([]); }}>{waiting} {waiting === 1 ? "proposal" : "proposals"} waiting</Button>}<form className="pc-aurora-composer" onSubmit={event => { event.preventDefault(); if (pending) queueUp(text); else void send(text, { draft: text }); }}>
        <ComposerMenu sheetOpen={open} canStartNew={turns.length > 0 || !!conversationId} busy={!!pending} onNew={startConversation} onContext={() => scopeButton.current?.click()} />
        {!context?.state.connected&&<span id="assistant-offline-reason" className="muted">Reconnecting… Send when pacer reconnects.</span>}<TextInput id="assistant-draft" disabled={!available && !text && !drafting} aria-describedby={!available?"assistant-unavailable-reason":undefined} data-autofocus value={text} aria-label="Ask pacer" placeholder="Ask about your tasks, dispatch or budget" onInput={event => { setText(event.currentTarget.value); typed(event.currentTarget.value); }} />
        <ChoicePicker ref={scopeButton} className="pc-aurora-scope" aria-label="Change context" value={choices.some(c => c.value === scopeValue) ? scopeValue : "dispatch"} options={pickerOptions} onValueChange={setScopeValue} />
        {pending && <IconButton icon="end-session" size="sm" className="pc-aurora-send" variant="secondary" aria-label="Stop answer" onClick={stop} />}
        <IconButton type="submit" icon="send" size="sm" className="pc-aurora-send" variant={pending || hasCard ? "secondary" : "primary"} aria-label={pending ? "Queue follow-up" : "Send"} aria-describedby={!available?"assistant-unavailable-reason":!context?.state.connected?"assistant-offline-reason":undefined} disabled={!context?.state.connected || !available || !text.trim()} title={!context?.state.connected ? "Reconnecting… Send when pacer reconnects." : undefined} />
      </form></>}</>} />
    <div className="sr-only" role="status" aria-live="polite" aria-atomic="true" data-assistant-announcer>{announcement}</div>
    {preferences.showButton && !open && <AuroraLauncher open={false} onClick={() => toggle()} shortcut={!narrow ? isMac() ? "⌘J" : "Ctrl J" : undefined} />}
  </div></div></DensityContext.Provider>;
}

/** A New task card carries its request to the composer through the composer's own saved draft. */
function saveDraft(goal: string, repo: string): void {
  try {
    const key = "pacer.delegate.v2", saved = JSON.parse(localStorage.getItem(key) ?? "{}") as Record<string, unknown>;
    localStorage.setItem(key, JSON.stringify({ ...saved, goal, ...(repo ? { repo } : {}) }));
  } catch { /* the composer opens empty */ }
}

interface Candidate { runners?: { id: string }[]; account: string; backend?: "pacer" | "executor"; available?: boolean; liveTools?: boolean; cli?: AssistantCli; reason?: string; models: { id: string; name: string }[] }
interface AccountDetail { name: string; label?: string; usage?: string; connection?: { base_url_host: string }; usageState?: import("../../../../src/types").UsageState }
function AssistantSetup({ api, refresh }: { api: { call: <T>(op: string, params: unknown) => Promise<T> }; refresh: () => Promise<void> }) {
  const dialogs = useDialogs();
  const [accounts, setAccounts] = useState<(Candidate & { name: string; note: string; local: boolean })[] | null>(null);
  const [error, setError] = useState<string | null>(null), [errorDetail, setErrorDetail] = useState<string | null>(null), [busy, setBusy] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    let live = true;
    void Promise.all([api.call<{ accounts: Candidate[] }>("assistant.candidates", {}), api.call<AccountDetail[]>("account.list", {})]).then(([candidates, details]) => {
      if (!live) return;
      setAccounts(candidates.accounts.map(candidate => {
        const detail = details.find(row => row.name === candidate.account);
        let location = "Endpoint";
        try { const host = new URL(`http://${detail?.connection?.base_url_host ?? ""}`).hostname; location = ["localhost", "127.0.0.1", "[::1]"].includes(host) ? "on this Mac" : host; } catch { /* Older services may omit connection details. */ }
        const local = location === "on this Mac" && detail?.usage === "unmetered";
        // The account's one usage record, quoted through usageView (ADR 0030).
        const view = usageView(detail?.usageState, Date.now() / 1000);
        return { ...candidate, name: detail?.label ?? candidate.account, local, note: [candidate.models.map(model => model.name).join(", "), location, detail?.usage === "unmetered" ? "unmetered" : view.figure.endsWith("%") ? view.summaryUsed : detail?.usage ?? view.figure].join(" · ") };
      }));
    }).catch(() => { if (live) { setError("Could not load accounts. Try again."); setErrorDetail(null); } });
    return () => { live = false; };
  }, [api, attempt]);
  // One row per account and backend: the same account can answer through pacer's agent and an agent CLI.
  const rowKey = (row: Candidate) => `${row.backend ?? "pacer"}:${row.account}`;
  const choose = async (row: Candidate) => {
    if (busy) return;
    setBusy(rowKey(row)); setError(null); setErrorDetail(null);
    try {
      const settings = await api.call<{ rev: number; backend?: string }>("assistant.settings.get", {});
      // Same trust confirmation as Settings when switching onto an agent CLI.
      if (row.backend === "executor" && settings.backend !== "executor" && !(await confirmExecutorTrust(dialogs.confirm, row.liveTools === true, row.cli))) return;
      await api.call("assistant.settings.set", { account: row.account, backend: row.backend ?? "pacer", runner: null, expect_rev: settings.rev });
      await refresh();
    } catch (error) { setError(error instanceof Error ? error.message : "Could not save the assistant account."); }
    finally { setBusy(null); }
  };
  // An agent CLI answers only after it passes the ask-mode check; run it from here, then reload the rows.
  const check = async (row: Candidate) => {
    if (busy) return;
    setBusy(rowKey(row)); setError(null); setErrorDetail(null);
    try {
      const result = await api.call<{ passed: boolean; reason?: string }>("assistant.selftest", { account: row.account });
      if (!result.passed) {
        setError(`${row.account}: ${askModeCheckCopy(result.reason, row.cli)}`);
        setErrorDetail(result.reason ?? null);
      }
      // Reload rows after a check; keep a failed check's alert (the effect must not clear it).
      setAttempt(n => n + 1);
    } catch (error) { setError(error instanceof Error ? error.message : "Could not run the ask-mode check."); }
    finally { setBusy(null); }
  };
  const primary = accounts?.find(account => account.local && account.backend !== "executor");
  return <section className="pc-assistant-setup" data-assistant-setup tabIndex={-1} aria-labelledby="assistant-setup-heading">
    <div className="pc-assistant-setup__intro"><AuroraAvatar /><div><h2 id="assistant-setup-heading">Choose where the assistant runs</h2><p>It answers on one account and never moves to another. Through pacer's agent it calls the account's model directly; through an agent CLI (Claude Code, Codex or OpenCode) it runs on this Mac after a one-time check, reaching pacer only through pacer's tools when that check proved them. Your question and what pacer reads for it go to that account's model.</p></div></div>
    {!!accounts?.length && <div className="pc-assistant-setup__accounts">{accounts.map(account => {
      const executor = account.backend === "executor", ready = !executor || account.available !== false;
      const cli = account.cli ?? "opencode";
      const plain = askModeCheckCopy(account.reason, account.cli);
      const tools = executorSetupToolsCopy(account.liveTools, cli);
      // Strong line owns `via {CLI}` once (shared product name); the note is status only (UI-15).
      const note = executor ? (ready ? tools.note : plain) : account.note;
      const noteTitle = executor && ready ? tools.title : note;
      return <div className="pc-assistant-setup__account" key={rowKey(account)}>
        <AgentMark agent={executor ? (agentKey(cli) ?? "opencode") : agentKey(markAgent(account.runners?.[0]?.id ?? account.account)) ?? "opencode"} size={16} labelled={false} />
        <div className="pc-assistant-setup__name"><strong>{executor ? `${account.name} · via ${assistantCliName(cli)}` : account.name}</strong><span title={noteTitle}>{note}</span></div>
        {ready
          ? <Button size="sm" variant={account === primary ? "primary" : "secondary"} busy={busy === rowKey(account)} disabled={!!busy} onClick={() => void choose(account)}>Use {account.name}</Button>
          : <Button size="sm" busy={busy === rowKey(account)} disabled={!!busy} onClick={() => void check(account)}>Check {account.name}</Button>}
      </div>;
    })}</div>}
    {!accounts && !error && <p role="status">Loading accounts…</p>}
    {accounts?.length === 0 && <p>No endpoint accounts are configured.</p>}
    {error && <Alert tone="error" title="Could not set up the assistant">{error}{errorDetail && <Disclosure summary="Technical details"><code className="pc-code-wrap">{errorDetail}</code></Disclosure>} <Button size="sm" onClick={() => { setError(null); setErrorDetail(null); setAttempt(n => n + 1); }}>Try again</Button></Alert>}
    <p>No endpoint you want here? <a className="pc-inline-link" href="#/settings/add-executor">Add an endpoint</a> in Settings › Dispatcher › Agents. Hide this button in <a className="pc-inline-link" href="#/settings/app">App preferences</a>.</p>
    {dialogs.dialog}
  </section>;
}
