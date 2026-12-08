import { isMacPlatform } from "./commands";
/** The app's one shortcut registry. Pure apart from attachKeyRegistry, so tests need no DOM. */
export interface Shortcut { keys: string; label: string; scope: "global" | string; run: () => void; allowInControl?: boolean }
export interface KeyInput {
  key: string; ctrlKey: boolean; metaKey: boolean; altKey: boolean; shiftKey?: boolean;
  /** The physical key ("KeyE"), used only when `key` is not a letter. */
  code?: string;
  target: unknown; preventDefault(): void; defaultPrevented?: boolean;
}
/** Shortcuts that start with a modifier, which are never the start of typing. */
const APP_WIDE = /^(Alt-|Shift-)?(Mod|Meta|Ctrl)-/;
const NOT_TEXT_INPUTS = new Set(["checkbox", "radio", "button", "submit", "reset", "range", "color", "file"]);
/** Single keys must not fire while someone is typing. Duck-typed so it works on DOM elements and test doubles alike. */
function isTextTarget(target: unknown): boolean {
  if (typeof target !== "object" || target === null) return false;
  const el = target as { tagName?: string; isContentEditable?: boolean; type?: string };
  const tag = el.tagName?.toUpperCase();
  return el.isContentEditable === true || tag === "TEXTAREA" || tag === "SELECT" || (tag === "INPUT" && !NOT_TEXT_INPUTS.has((el.type ?? "text").toLowerCase()));
}

/** controlActive: a terminal has control (only allowInControl keys run). blocked: a modal dialog owns the keyboard (nothing runs). */
export function createKeyRegistry(opts: { controlActive: () => boolean; blocked?: () => boolean; timeoutMs?: number; now?: () => number; mac?: boolean }) {
  const timeout = opts.timeoutMs ?? 1000, now = opts.now ?? (() => Date.now());
  const mac = opts.mac ?? isMacPlatform();
  const shortcuts: Shortcut[] = [];
  const listeners = new Set<() => void>();
  const notify = () => { for (const listener of listeners) listener(); };
  let scope: string | null = null, pending: { keys: string; at: number } | null = null;
  const claims: ((target: unknown) => boolean)[] = [];
  const shortcutsIn = (claimed: boolean) => shortcuts.filter(s => (s.scope === "global" || (s.scope === scope && !claimed)) && (!claimed || APP_WIDE.test(s.keys)) && (!opts.controlActive() || s.allowInControl));
  return {
    register(shortcut: Shortcut): () => void {
      shortcuts.push(shortcut);
      notify();
      return () => { const at = shortcuts.indexOf(shortcut); if (at >= 0) { shortcuts.splice(at, 1); notify(); } };
    },
    /**
     * Claims the keyboard for a surface laid over the page. While `owns` is true for a key's target, plain keys, Escape and
     * the page's shortcuts do not run; the app-wide modifier shortcuts (⌘K, Ctrl-J) do. Returns the release.
     */
    claim(owns: (target: unknown) => boolean): () => void {
      claims.push(owns);
      return () => { const at = claims.indexOf(owns); if (at >= 0) claims.splice(at, 1); };
    },
    subscribe(listener: () => void): () => void { listeners.add(listener); return () => { listeners.delete(listener); }; },
    setScope(next: string | null) { scope = next; pending = null; },
    scope: (): string | null => scope,
    list: (): Shortcut[] => [...shortcuts],
    handle(e: KeyInput): boolean {
      if (e.defaultPrevented || opts.blocked?.()) return false;
      const claimed = claims.some(owns => owns(e.target));
      const active = () => shortcutsIn(claimed);
      // A sequence never spans the page and the surface over it.
      if (claimed) pending = null;
      // Shift-Mod-<letter>: ⇧⌘ on macOS, Ctrl+Shift elsewhere. Only a registered one is taken; any other falls through as before.
      if (e.shiftKey && !e.altKey && (mac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey)) {
        // The character, as everywhere in this registry, so it follows the layout; the physical key only when no letter came through.
        const letter = /^[a-z]$/i.test(e.key) ? e.key.toLowerCase() : e.code && /^Key[A-Z]$/.test(e.code) ? e.code.slice(3).toLowerCase() : e.key.toLowerCase();
        const match = active().find(s => s.keys === `Shift-Mod-${letter}`);
        if (match) { pending = null; e.preventDefault(); match.run(); return true; }
      }
      if (e.altKey) {
        const mod = mac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
        const match = mod && !e.shiftKey ? active().find(s => s.keys === `Alt-Mod-${e.key.toLowerCase()}`) : undefined;
        if (!match) return false;
        pending = null; e.preventDefault(); match.run(); return true;
      }
      // Browsers treat ⌘[ and ⌘] (and their Ctrl twins) inside a text field as text navigation; let them reach the field.
      if ((e.metaKey || e.ctrlKey) && (e.key === "[" || e.key === "]") && isTextTarget(e.target)) { pending = null; return false; }
      // Mod-k also answers to Cmd, so ⌘K and Ctrl-K are one binding. Mod-b is ⌘B on macOS and Ctrl-b elsewhere, which leaves
      // Ctrl-b (a terminal multiplexer prefix) free for a shell on macOS.
      const letter = e.key.toLowerCase();
      const modK = (e.metaKey || e.ctrlKey) && !e.shiftKey && letter === "k";
      const modB = letter === "b" && !e.shiftKey && (mac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey);
      if (e.metaKey && !modK && !modB) {
        if (e.ctrlKey) return false;
        const match = active().find(s => s.keys === `Meta-${e.key}`);
        if (!match) return false;
        pending = null; e.preventDefault(); match.run(); return true;
      }
      const token = modK ? "Mod-k" : modB ? "Mod-b" : e.ctrlKey ? `Ctrl-${e.key}` : e.key;
      if (e.ctrlKey && e.key === "Control") return false;
      // Escape, Mod-k, Mod-b and Ctrl combinations stay available in text fields; plain keys do not.
      if (!e.ctrlKey && token !== "Escape" && token !== "Mod-k" && token !== "Mod-b" && isTextTarget(e.target)) { pending = null; return false; }
      if (pending && now() - pending.at > timeout) pending = null;
      const candidates = active();
      for (const keys of pending ? [`${pending.keys} ${token}`, token] : [token]) {
        const match = candidates.find(s => s.keys === keys);
        if (match) { pending = null; e.preventDefault(); match.run(); return true; }
        if (candidates.some(s => s.keys.startsWith(`${keys} `))) { pending = { keys, at: now() }; return false; }
      }
      pending = null;
      return false;
    },
  };
}
export type KeyRegistry = ReturnType<typeof createKeyRegistry>;

/** Apple platforms use ⌘ where others use Ctrl. */
export const isApplePlatform = (platform: string = globalThis.navigator?.platform ?? ""): boolean => /mac|iphone|ipad/i.test(platform);
/** A registry key for the platform's command modifier: `Meta-n` on Apple platforms, `Ctrl-n` elsewhere. */
export const modShortcut = (key: string, apple = isApplePlatform()): string => `${apple ? "Meta" : "Ctrl"}-${key}`;
/** How a modifier shortcut is written for people: ⌘N, Ctrl+N. */
export const shortcutLabel = (keys: string): string => keys.replace(/^Meta-(.)$/, (_, k: string) => `⌘${k.toUpperCase()}`).replace(/^Ctrl-(.)$/, (_, k: string) => `Ctrl+${k.toUpperCase()}`);
/**
 * ⌘N (Ctrl+N elsewhere) opens the New task composer. The shell registers it once; the title-bar and Dispatch
 * "New task" buttons show `shortcutLabel(newTaskShortcut(...).keys)` and call the same `run`.
 */
export function newTaskShortcut(run: () => void, apple = isApplePlatform()): Shortcut {
  return { keys: modShortcut("n", apple), label: "New task", scope: "global", run };
}

/**
 * ⇧⌘E (Ctrl+Shift+E elsewhere) turns the assistant sheet into its full view and back, and opens it at that size when it
 * is closed. No other shortcut here uses Shift with the command key; ⌘J / Ctrl-J stays the key that opens and closes.
 */
export const ASSISTANT_SIZE_KEYS = "Shift-Mod-e";
export function assistantSizeShortcut(run: () => void): Shortcut {
  return { keys: ASSISTANT_SIZE_KEYS, label: "Expand or collapse the assistant", scope: "global", run };
}
/** How a Shift-Mod shortcut is written for people: ⇧⌘E on Apple platforms, Ctrl+Shift+E elsewhere. */
export const shiftModLabel = (keys: string, apple = isApplePlatform()): string => {
  const key = keys.replace(/^Shift-Mod-/, "").toUpperCase();
  return apple ? `⇧⌘${key}` : `Ctrl+Shift+${key}`;
};

/** The only DOM-touching export: one keydown listener for the whole app. */
export function attachKeyRegistry(registry: KeyRegistry, target: Window): () => void {
  const listener = (e: KeyboardEvent) => { registry.handle(e); };
  target.addEventListener("keydown", listener);
  return () => target.removeEventListener("keydown", listener);
}

/** Overview bindings and their compact footer vocabulary share one registry definition. */
export const overviewHints = [
  { keys: "j k", label: "select" }, { keys: "Enter", label: "act" }, { keys: "v", label: "review" },
  { keys: "d", label: "delegate" }, { keys: "1–4", label: "repo filter" }, { keys: "x", label: "dismiss" },
];
