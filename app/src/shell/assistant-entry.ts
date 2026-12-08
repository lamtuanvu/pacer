import { useEffect, useState } from "preact/hooks";

/**
 * The assistant's entry point for the rest of the shell. This module stays in the main bundle and is tiny: the sheet
 * itself loads lazily. The ⌘K menu's `?` mode (a follow-up to the command menu) calls `assistantEntry.ask(...)`, and
 * shows the mode only while `assistantEntry.available()` is true (UI-13).
 */
export interface AssistantRequest {
  /** Sent as the question when present; the sheet opens either way. */
  text?: string;
  /** ⌘↵ in the menu asks in a new conversation; Enter continues the current one. */
  newConversation?: boolean;
}
type Listener = (request: AssistantRequest) => void;
const listeners = new Set<Listener>();
const watchers = new Set<() => void>();
let ready = false, pending: AssistantRequest | null = null;
export const assistantEntry = {
  /** True once the service reports the assistant usable. Set by the sheet's host. */
  available: (): boolean => ready,
  setAvailable(next: boolean): void { if (next !== ready) { ready = next; watchers.forEach(w => w()); } },
  /** Re-renders the caller when availability changes. */
  watch(watcher: () => void): () => void { watchers.add(watcher); return () => { watchers.delete(watcher); }; },
  ask(request: AssistantRequest = {}): void {
    if (listeners.size) listeners.forEach(l => l(request)); else pending = request;
  },
  /** The host registers here; a request made before it loaded is delivered once. */
  listen(listener: Listener): () => void {
    listeners.add(listener);
    if (pending) { const request = pending; pending = null; listener(request); }
    return () => { listeners.delete(listener); };
  },
};

/**
 * The assistant's lazy host. `host` is undefined until the host's chunk has loaded, and null when it could not be. The
 * `#/assistant` route only names the place: the host draws the full view there, as the expanded sheet.
 */
type Host = typeof import("./assistant/AssistantHost").default;
let host: Host | null | undefined;
const hostWatchers = new Set<() => void>(), changed = () => hostWatchers.forEach(w => w());
export const assistantPage = {
  watch(watcher: () => void): () => void { hostWatchers.add(watcher); return () => { hostWatchers.delete(watcher); }; },
  load(): void { host = undefined; changed(); void import("./assistant/AssistantHost").then(m => { host = m.default; }, () => { host = null; }).then(changed); },
};
export function useAssistantHost() {
  const [now, set] = useState(() => host);
  // Read again once watching: the chunk may have arrived since this was drawn.
  useEffect(() => { const read = () => set(() => host); read(); return assistantPage.watch(read); }, []);
  return now;
}

/**
 * The assistant's size and its full view's panels, kept for this browser: the sheet opens at the size it was left at.
 * A change made in another window applies at this window's next open; it never resizes a sheet already open here.
 * `full` is whether the full view is on screen now; the shell then hides the page's own side panels and lends the full
 * view its panel toggles (the top bar's, ⌘B and ⌥⌘B), and `close` asks the host to leave it (⌘W in the desktop app).
 */
export interface AssistantView { expanded: boolean; chats: boolean; details: boolean }
const VIEW_KEY = "pacer.assistant.view";
function readView(): AssistantView {
  try {
    const saved = JSON.parse(localStorage.getItem(VIEW_KEY) ?? "{}") as Partial<AssistantView>;
    return { expanded: saved.expanded === true, chats: saved.chats !== false, details: saved.details !== false };
  } catch { return { expanded: false, chats: true, details: true }; }
}
// `view` is this window's: what its sheet shows now. What is stored is the last choice made in any window of this browser.
let view: AssistantView | null = null, full = false, closer: (() => boolean) | null = null;
const viewWatchers = new Set<() => void>(), viewChanged = () => viewWatchers.forEach(w => w());
export const assistantView = {
  get: (): AssistantView => (view ??= readView()),
  /** Takes up what was stored last, from any window: each open of the sheet starts from it. */
  reload(): AssistantView { view = readView(); viewChanged(); return view; },
  /** A choice made here: it changes this window's view and the stored one, field by field, and nothing else of either. */
  set(patch: Partial<AssistantView>): void {
    view = { ...assistantView.get(), ...patch };
    try { localStorage.setItem(VIEW_KEY, JSON.stringify({ ...readView(), ...patch })); } catch { /* kept for this page only */ }
    viewChanged();
  },
  full: (): boolean => full,
  setFull(next: boolean): void { if (next !== full) { full = next; viewChanged(); } },
  /** The host's way out of the full view; false when there is nothing to leave. */
  onClose(next: () => boolean): () => void { closer = next; return () => { if (closer === next) closer = null; }; },
  close: (): boolean => !!full && !!closer?.(),
  watch(watcher: () => void): () => void {
    viewWatchers.add(watcher);
    // Another window's choices are taken up at this window's next open (`reload`), never under a sheet already on screen.
    return () => { viewWatchers.delete(watcher); };
  },
};
export function useAssistantView(): AssistantView & { full: boolean } {
  const read = () => ({ ...assistantView.get(), full: assistantView.full() });
  const [now, set] = useState(read);
  useEffect(() => { const update = () => set(read()); update(); return assistantView.watch(update); }, []);
  return now;
}
