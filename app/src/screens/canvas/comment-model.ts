/** Comments on the canvas without the DOM: numbers, words, groups, what the send bar offers, and where pins go. */
import { agentInfo, agentKey } from "../../../../src/view-model/agents";
import type { Located } from "../../../../src/canvas/anchor";
import type { DeliveryState, Thread } from "../../../../src/canvas/comments";
import type { BoardState } from "../../../../src/canvas/scan";
import type { SeenAttachment } from "../../data/canvas";

/** A thread with its number, which is its place in the project's list: threads are never deleted. */
export type Numbered = Thread & { n: number };
export const numberThreads = (threads: Thread[]): Numbered[] => threads.map((t, i) => ({ ...t, n: i + 1 }));

export const COMMENT_LIMIT = 4000;
export const textProblem = (text: string): string | null =>
  text.length > COMMENT_LIMIT ? `A comment can have ${COMMENT_LIMIT.toLocaleString("en")} characters; this one has ${text.length.toLocaleString("en")}.` : null;

// --- Words ------------------------------------------------------------------

type Word = { label: string; tone: "neutral" | "info" | "good" };
const DELIVERY_WORDS: Record<DeliveryState, Word> = {
  draft: { label: "Draft", tone: "neutral" }, queued: { label: "Queued", tone: "neutral" }, delivered: { label: "Delivered", tone: "info" },
  read: { label: "Read by agent", tone: "info" }, addressed: { label: "Addressed", tone: "good" },
};
/** The one word for where a thread is. */
export const threadWord = (t: Thread): Word => t.state === "resolved" ? { label: "Resolved", tone: "neutral" } : DELIVERY_WORDS[t.delivery] ?? DELIVERY_WORDS.draft;

/** The start of the thread for names read aloud: whole words, as many as fit. */
export function firstWords(t: Thread, max = 60): string {
  const text = (t.comments[0]?.text ?? "").replace(/\s+/g, " ").trim();
  if (text.length <= max) return text;
  const cut = text.lastIndexOf(" ", max);
  return `${text.slice(0, cut > 0 ? cut : max)}…`;
}
export const threadName = (t: Numbered, changed = false): string => `Comment ${t.n}, ${threadWord(t).label.toLowerCase()}${t.state === "addressed" && t.delivery !== "addressed" ? ", addressed" : ""}${changed ? ", element changed" : ""}. ${firstWords(t)}`;

/** A board element in words, from what the board said of it: its tag (or id) and its text. Never markup. */
export function elementParts(a: { selector?: string; text?: string }): { tag: string; text: string } | null {
  const last = a.selector?.split(" > ").at(-1) ?? "";
  const tag = /^#/.test(last) ? last : /^[a-z][a-z0-9-]*/.exec(last)?.[0] ?? "";
  const text = a.text?.trim() ?? "";
  return tag || text ? { tag: tag || "text", text } : null;
}
export function elementWords(a: { selector?: string; text?: string }): string {
  const parts = elementParts(a);
  return !parts ? "Whole board" : parts.text ? `${parts.tag} “${parts.text}”` : parts.tag;
}

/** An agent's short name from its participant id; `authorOf` knows which agent runs a task. */
export function agentName(participant: string, authorOf: (task: string) => string | undefined = () => undefined): string {
  if (participant === "human") return "You";
  const [kind, id = ""] = participant.split(":");
  const agent = kind === "task" ? authorOf(id) : id;
  if (agent && agentKey(agent)) return agentInfo(agent).name;
  return kind === "task" && id ? `Task ${id}` : "The agent";
}
/** The agent behind a participant, for its mark. */
export const agentOf = (participant: string, authorOf: (task: string) => string | undefined): string => {
  const [kind, id = ""] = participant.split(":");
  return (kind === "task" ? authorOf(id) : id) || "task";
};

// --- The agent on a view ----------------------------------------------------

/** The service renews a waiting agent every 30 s; without news for this long it is not waiting any more. */
const WAITING_MS = 60_000;
export const isWaiting = (a: SeenAttachment, nowMs: number): boolean => a.waiting && nowMs - a.seenMs < WAITING_MS;
/** A task that takes no more work cannot listen. */
const holderGone = (a: SeenAttachment): boolean => a.kind === "task" && !!a.holder
  && (a.holder.taskState === null || !["queued", "running"].includes(a.holder.taskState) && !a.holder.worktreeExists);
/** The agent that gets a view's comments, if any. */
export const listener = (attachments: SeenAttachment[], view: string): SeenAttachment | null => attachments.find(a => a.view === view && !holderGone(a)) ?? null;
/** Comments on this view reach someone: an attached agent, or the task whose view it is. */
/** A design run's own view (`checkout:run-<run id>`): its boards are the work the person accepted, and the run's revision takes comments on them. */
const runView = (view: string): boolean => /^checkout:run-run_[a-z2-7]{10}$/.test(view);
export const reachesAgent = (attachments: SeenAttachment[], view: string): boolean => view.startsWith("task:") || runView(view) || !!listener(attachments, view);

/** Sessions pacer's hooks reach at their next turn; any other session gets comments only while it waits. */
const HOOKED = /^external:(claude-code|codex):./;
/** A session does not say when it ends; a task's state is known. */
const silent = (a: SeenAttachment, nowMs: number): boolean => a.kind === "session" && nowMs - a.lastSeenAt * 1000 >= WAITING_MS;
export interface AgentStatus { tone: "waiting" | "idle" | "none"; title: string; detail: string; agent: string | null }
export function agentStatus(attachments: SeenAttachment[], view: string, nowMs: number, authorOf: (task: string) => string | undefined, stepOver: (task: string) => boolean = () => false): AgentStatus {
  const a = listener(attachments, view), task = view.startsWith("task:") ? `task:${view.slice(5)}` : null;
  if (!a && runView(view)) return { tone: "idle", title: "The run's chosen boards", detail: "Comments you send go to the run's revision, which starts when you ask for a revise.", agent: null };
  if (!a && !task) return { tone: "none", title: "No agent is listening", detail: "Send to an agent starts a task with your comments.", agent: null };
  const who = a?.participant ?? task!, name = agentName(who, authorOf), agent = agentOf(who, authorOf);
  if (a && isWaiting(a, nowMs)) return { tone: "waiting", title: `${name} is waiting for comments`, detail: "A comment you send arrives straight away.", agent };
  // A design run's step that is over (a critique that reported) takes no comments: the service sends them to the run's revision (src/canvas/deliver.ts).
  if (!a && stepOver(view.slice(5))) return { tone: "idle", title: `${name} made this board`, detail: "Its step is over. Comments you send go to the run's revision, which starts when you ask for a revise.", agent };
  if (!a) return { tone: "idle", title: `${name} made this board`, detail: "Comments you send go to its task.", agent };
  const turn = a.kind === "task" || HOOKED.test(a.participant);
  if (silent(a, nowMs)) return { tone: "idle", title: `${name} is not waiting`, detail: `No word from it lately. ${turn ? "It reads comments at its next turn, if it has one." : "It gets comments if it waits for them again."}`, agent };
  return { tone: "idle", title: `${name} is attached, not waiting`, detail: turn ? "It reads comments at its next turn." : "It gets comments when it next waits for them.", agent };
}

// --- The list and the send bar ----------------------------------------------

export type ThreadFilter = "open" | "resolved" | "all";
export const matches = (t: Thread, f: ThreadFilter): boolean => f === "all" || (f === "resolved") === (t.state === "resolved");
export const isDraft = (t: Thread): boolean => t.state !== "resolved" && t.delivery === "draft";
export type GroupId = "drafts" | "you" | "agent" | "resolved";
export const GROUP_TITLES: Record<GroupId, string> = { drafts: "Drafts", you: "Needs you", agent: "With the agent", resolved: "Resolved" };
/** Whose turn it is: unsent words are the person's, an addressed thread or an agent's reply waits for them. */
export function groupOf(t: Thread): GroupId {
  if (t.state === "resolved") return "resolved";
  if (t.delivery === "draft") return "drafts";
  return t.state === "addressed" || t.comments.at(-1)?.author !== "human" ? "you" : "agent";
}
/** `held`: a thread that stays in a group it may have left since, unless it is a draft: unsent words always show as Drafts. */
export function groupThreads(threads: Numbered[], held?: { id: string; group: GroupId }): { id: GroupId; threads: Numbered[] }[] {
  return (["drafts", "you", "agent", "resolved"] as const).map(id => ({ id, threads: threads.filter(t => (held?.id === t.id && groupOf(t) !== "drafts" ? held.group : groupOf(t)) === id) })).filter(g => g.threads.length);
}
/** The board a thread is drawn on: its own, else the one with its id (its task was merged, say). */
export function boardFor<B extends Pick<BoardState, "id" | "view">>(t: Thread, boards: B[]): B | undefined {
  const same = boards.filter(b => b.id === t.anchor.board);
  return same.find(b => b.view === t.anchor.view) ?? same.find(b => b.view === "base") ?? same[0];
}

export interface SendPlan {
  drafts: number;
  /** The drafts the label counts: Send sends exactly these. */
  draftThreads: Numbered[];
  /** The views whose drafts no agent would get. With any other draft too, the drafts are sent normally and these queue. */
  startViews: string[] | null;
  /** Comments sent but not picked up, per view. */
  queued: { view: string; threads: Numbered[]; since: number }[];
}
export function sendPlan(threads: Numbered[], attachments: SeenAttachment[]): SendPlan {
  const drafts = threads.filter(isDraft);
  const views = [...new Set(drafts.map(t => t.anchor.view))];
  const queued = threads.filter(t => t.state !== "resolved" && t.delivery === "queued");
  return {
    drafts: drafts.length,
    draftThreads: drafts,
    startViews: views.length && !views.some(v => reachesAgent(attachments, v)) ? views : null,
    queued: [...new Set(queued.map(t => t.anchor.view))].map(view => {
      const list = queued.filter(t => t.anchor.view === view);
      return { view, threads: list, since: Math.min(...list.map(t => t.updatedAt)) };
    }),
  };
}
/** The service's reason while the agent's turn starts (src/canvas/deliver.ts). */
export const STARTING = "The agent is starting.";
/**
 * The view's queued comments are with a task whose turn is starting. The service gives its reason only when it sends, so the task's
 * state, which may come a little later, and the attention item raised after some minutes say when that is over.
 */
export const isStarting = (taskState: string | undefined, reason: string | undefined, sentS: number, raised: boolean): boolean =>
  !raised && (taskState === "queued" || reason === STARTING && (taskState === "running" || taskState !== "stopped" && sentS < 30));
export const commentCount = (n: number): string => `${n} ${n === 1 ? "comment" : "comments"}`;

// --- Geometry ---------------------------------------------------------------

export const PIN_SIZE = 24;
/** Pins closer than this on screen become one. */
export const PIN_MERGE = 28;
type Point = { x: number; y: number };
const within = (n: number, max: number): number => Number.isFinite(n) ? Math.min(Math.max(0, n), Math.max(0, max)) : 0;

/** What a board's frame said about itself; a board may lie, so nothing here is trusted further than its own box. */
export interface FrameGeometry { at: Record<string, Located>; scroll: Point }
export const NO_GEOMETRY: FrameGeometry = { at: {}, scroll: { x: 0, y: 0 } };

export interface PlacedPin { threads: Numbered[]; left: number; top: number; changed: boolean }
const lookedFor = (t: Thread): boolean => !!(t.anchor.selector || t.anchor.text);
/** The element a thread pointed at is gone, and the board was asked. */
export const elementChanged = (t: Thread, g: FrameGeometry): boolean => lookedFor(t) && g.at[t.id]?.found === "point";
/** The element is where it was, with other text: what an addressed comment asked for, or a change since. */
export const textChanged = (t: Thread, g: FrameGeometry): boolean => lookedFor(t) && g.at[t.id]?.found === "retext";

/**
 * Pins of one board, in screen pixels from its box's corner: the pin's tip (its lower left) is the anchor point. Pins
 * never leave the box, so they cannot cover its header or another board. Ones close together merge, except the
 * selected one. A thread with neither an element nor a position on the board is not placed.
 */
export function placePins(threads: Numbered[], board: { w: number; h: number }, zoom: number, g: FrameGeometry, selected: string | null): { pins: PlacedPin[]; unplaced: Numbered[] } {
  const pins: PlacedPin[] = [], unplaced: Numbered[] = [];
  for (const t of threads) {
    const at = g.at[t.id] ?? { x: t.anchor.boardX, y: t.anchor.boardY, found: "point" as const };
    if (at.found === "point" && (at.x < 0 || at.y < 0 || at.x > board.w || at.y > board.h + Math.max(0, g.scroll.y))) { unplaced.push(t); continue; }
    const left = within((at.x - g.scroll.x) * zoom, board.w * zoom - PIN_SIZE), top = within((at.y - g.scroll.y) * zoom - PIN_SIZE, board.h * zoom - PIN_SIZE);
    const near = t.id === selected ? undefined : pins.find(p => p.threads[0]!.id !== selected && Math.hypot(p.left - left, p.top - top) < PIN_MERGE);
    const changed = elementChanged(t, g);
    if (near) { near.threads.push(t); near.changed ||= changed; } else pins.push({ threads: [t], left, top, changed });
  }
  return { pins, unplaced };
}
/** "6 to 8", "1, 3 and 4". */
export function numberWords(ns: number[]): string {
  if (ns.length > 2 && ns.every((n, i) => !i || n === ns[i - 1]! + 1)) return `${ns[0]} to ${ns.at(-1)}`;
  return ns.length < 2 ? String(ns[0] ?? "") : `${ns.slice(0, -1).join(", ")} and ${ns.at(-1)}`;
}
/** Which thread a merged pin opens: the one after the thread last opened. */
export const nextInPin = (threads: Numbered[], after: number): Numbered => threads.find(t => t.n > after) ?? threads[0]!;

/** An element's rectangle as drawn: in screen pixels, cut to the board's box. */
export function outlineRect(rect: { x: number; y: number; w: number; h: number }, board: { w: number; h: number }, zoom: number, scroll: Point): { x: number; y: number; w: number; h: number } {
  const x = within(rect.x - scroll.x, board.w), y = within(rect.y - scroll.y, board.h);
  const right = within(rect.x - scroll.x + rect.w, board.w), bottom = within(rect.y - scroll.y + rect.h, board.h);
  return { x: x * zoom, y: y * zoom, w: Math.max(0, right - x) * zoom, h: Math.max(0, bottom - y) * zoom };
}

export const COMPOSER = { w: 288, h: 260, gap: 32, pad: 8 };
/** Where the composer goes in the stage: right of the point, left of it when there is no room, always inside. */
export function composerPosition(point: Point, stage: { width: number; height: number }): Point {
  const right = point.x + COMPOSER.gap, left = point.x - COMPOSER.gap - COMPOSER.w;
  const x = right + COMPOSER.w + COMPOSER.pad <= stage.width || left < COMPOSER.pad ? right : left;
  const keep = (n: number, room: number) => Math.max(COMPOSER.pad, Math.min(n, room - COMPOSER.pad));
  return { x: keep(x, stage.width - COMPOSER.w), y: keep(point.y - COMPOSER.gap, stage.height - COMPOSER.h) };
}
