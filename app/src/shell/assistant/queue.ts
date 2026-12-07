/** Follow-ups typed while the assistant answers. They wait in this tab's session storage, each under the chat it was typed in. */
export interface QueuedFollowUp { id: string; text: string }

export const QUEUE_KEY = "pacer.assistant.queue.v1";
/** The most follow-ups one chat holds. */
export const QUEUE_LIMIT = 5;
export const QUEUE_FULL = "Five follow-ups are already waiting.";

type Stored = Record<string, QueuedFollowUp[]>;

/** Used when session storage is unavailable, so a queue still works until the tab is closed. */
let memory: Stored = {};

const valid = (item: unknown): item is QueuedFollowUp => !!item && typeof item === "object" && typeof (item as QueuedFollowUp).id === "string" && typeof (item as QueuedFollowUp).text === "string" && !!(item as QueuedFollowUp).id;

/** Reads every chat's queue. Anything that is not a list of `{id, text}` is ignored, never thrown. */
function read(): Stored {
  try {
    const raw = sessionStorage.getItem(QUEUE_KEY);
    if (raw === null) return memory;
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const out: Stored = {};
    for (const [chat, items] of Object.entries(parsed)) {
      if (!Array.isArray(items)) continue;
      const kept = items.filter(valid).slice(0, QUEUE_LIMIT).map(({ id, text }) => ({ id, text }));
      if (kept.length) out[chat] = kept;
    }
    return out;
  } catch { return memory; }
}

function write(all: Stored): void {
  memory = all;
  try { sessionStorage.setItem(QUEUE_KEY, JSON.stringify(all)); } catch { /* the in-memory copy serves until storage works */ }
}

const put = (all: Stored, chat: string, items: QueuedFollowUp[]): Stored => {
  const { [chat]: _old, ...rest } = all;
  return items.length ? { ...rest, [chat]: items } : rest;
};

/** The follow-ups waiting in a chat, oldest first. */
export function list(chat: string): QueuedFollowUp[] { return read()[chat] ?? []; }

/** Adds a follow-up at the end. Refused (null) when the chat already holds five. */
export function enqueue(chat: string, id: string, text: string): QueuedFollowUp | null {
  const all = read(), items = all[chat] ?? [];
  if (items.length >= QUEUE_LIMIT) return null;
  const item = { id, text };
  write(put(all, chat, [...items, item]));
  return item;
}

/** Takes one follow-up out: sent, or removed by the user. */
export function remove(chat: string, id: string): void {
  const all = read();
  write(put(all, chat, (all[chat] ?? []).filter(i => i.id !== id)));
}
