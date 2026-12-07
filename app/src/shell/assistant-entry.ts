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
 * The assistant's lazy host, and where it draws the full view (`#/assistant`): the route mounts the place, and the host
 * fills it. `host` is undefined until the host's chunk has loaded, and null when it could not be.
 */
type Host = typeof import("./assistant/AssistantHost").default;
let place: HTMLElement | null = null, host: Host | null | undefined;
const placeWatchers = new Set<() => void>(), changed = () => placeWatchers.forEach(w => w());
export const assistantPage = {
  element: (): HTMLElement | null => place,
  mount(element: HTMLElement | null): void { place = element; changed(); },
  watch(watcher: () => void): () => void { placeWatchers.add(watcher); return () => { placeWatchers.delete(watcher); }; },
  load(): void { host = undefined; changed(); void import("./assistant/AssistantHost").then(m => { host = m.default; }, () => { host = null; }).then(changed); },
};
export function useAssistantHost() {
  const [now, set] = useState(() => host);
  // Read again once watching: the chunk may have arrived since this was drawn.
  useEffect(() => { const read = () => set(() => host); read(); return assistantPage.watch(read); }, []);
  return now;
}
