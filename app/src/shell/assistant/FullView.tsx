import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { AuroraAvatar } from "../../ds/AuroraSheet";
import { Button, IconButton } from "../../ds/Button";
import { SearchInput } from "../../ds/Controls";
import { Icon } from "../../ds/icons";
import { Pill } from "../../ds/Pill";
import { Tooltip } from "../../ds/Tooltip";
import { isMacPlatform } from "../../keys/commands";
import { ASSISTANT_SIZE_KEYS, shiftModLabel } from "../../keys/registry";
import { useMedia } from "../narrow";
import { ChatList, keptFor } from "./ChatsMenu";
import { ContextMeter } from "./ContextMeter";
import { RunsOnColumn } from "./RunsOn";
import type { Assistant } from "./engine";

/** Below this width the full view has no room for its panels: the chats are a menu and the details come from the agent pill. */
export const PANEL_ROOM = "(min-width: 1100px)";
/** Whether the full view shows its panels now: the window has room, and the user has not hidden them. */
export function usePanels(assistant: Assistant) {
  const room = useMedia(PANEL_ROOM, true) && assistant.full;
  return { room, chats: room && assistant.panels.chats, details: room && assistant.panels.details };
}

const mac = () => isMacPlatform();
const keyLabel = (keys: string) => mac() ? keys.replace("Mod", "⌘").replace("Alt-", "⌥").replace(/-/g, "") : keys.replace("Mod", "Ctrl").replace(/-/g, "+");

/** The sheet's one control group at its top right: Expand (or Collapse in the full view) and Close. */
export function SizeControls({ assistant, narrow }: { assistant: Assistant; narrow: boolean }) {
  const full = assistant.full, size = shiftModLabel(ASSISTANT_SIZE_KEYS);
  return <div role="group" aria-label="Assistant size" className="pc-assistant-size">
    {!narrow && <Tooltip text={full ? "Collapse to the sheet" : "Expand to the full view"} shortcut={size}>
      <Button size="sm" variant="quiet" className="pc-assistant-size__toggle" aria-label={full ? "Collapse assistant" : "Expand assistant"} aria-keyshortcuts={mac() ? "Shift+Meta+E" : "Shift+Control+E"} onClick={() => { assistant.toggleSize(); assistant.focusEntry(); }}>
        <Icon name={full ? "back-to-sheet" : "full-view"} /><span>{full ? "Collapse" : "Expand"}</span>
      </Button>
    </Tooltip>}
    <Tooltip text="Close" shortcut={narrow ? undefined : mac() ? "⌘J" : "Ctrl J"}>
      <IconButton icon="close" size="sm" variant="quiet" className="pc-assistant-size__close" aria-label="Close assistant" onClick={assistant.close} />
    </Tooltip>
  </div>;
}

/** Shows or hides one of the full view's panels. It stays where it is in both states, so it keeps focus. */
export function PanelToggle({ assistant, side }: { assistant: Assistant; side: "chats" | "details" }) {
  const open = assistant.panels[side], name = side === "chats" ? "chats" : "chat details";
  return <Tooltip text={`${open ? "Hide" : "Show"} ${name}`} shortcut={keyLabel(side === "chats" ? "Mod-B" : "Alt-Mod-B")}>
    <IconButton icon={side === "chats" ? "panel-left" : "panel-right"} size="sm" variant="quiet" className="pc-assistant-panel-toggle" aria-label={`${open ? "Hide" : "Show"} ${name}`} aria-pressed={open} aria-controls={open ? `assistant-${side}-panel` : undefined}
      onClick={() => assistant.panels.set({ [side]: !open })} />
  </Tooltip>;
}

/** The full view's title: the chat's, its state, and Fork chat (AssistantFull board). */
export function FullTitle({ assistant }: { assistant: Assistant }) {
  const { title, pending, fork, forking } = assistant;
  return <div className="pc-assistant-full__title">
    <h2 title={title}>{title}</h2>
    {pending && <Pill tone="info">Working</Pill>}
    <span className="grow" />
    {fork && <Button size="sm" variant="secondary" className="pc-assistant-full__fork" busy={forking} aria-label="Fork chat" title="Copy this chat into a new one" onClick={() => void fork()}><Icon name="fork" /><span>Fork chat</span></Button>}
  </div>;
}

/** The chats, in the full view's left panel: find one, start one. */
export function ChatPanel({ assistant }: { assistant: Assistant }) {
  const [query, setQuery] = useState("");
  const kept = keptFor(assistant), root = useRef<HTMLElement>(null), at = useRef<string | null>(null);
  // A row keeps focus when the list is drawn in a new order. A press elsewhere that takes no focus puts it down.
  useEffect(() => {
    const note = (event: Event) => {
      const el = event.target instanceof Element ? event.target : null, row = el?.closest<HTMLElement>("#assistant-chats-panel [data-chat]");
      at.current = row && (event.type === "focusin" || el!.closest(":focus")) ? row.dataset.chat ?? null : null;
    };
    document.addEventListener("focusin", note); document.addEventListener("pointerdown", note, true);
    return () => { document.removeEventListener("focusin", note); document.removeEventListener("pointerdown", note, true); };
  }, []);
  useLayoutEffect(() => { if (at.current && document.activeElement === document.body) root.current?.querySelector<HTMLElement>(`[data-chat="${CSS.escape(at.current)}"]`)?.focus(); });
  return <nav ref={root} id="assistant-chats-panel" className="pc-assistant-chat-panel" aria-label="Chats" data-assistant-chats>
    <div className="pc-assistant-chat-panel__head"><AuroraAvatar size="sm" /><strong className="grow">Chats</strong><Button size="sm" onClick={() => { setQuery(""); assistant.newChat(); }}>New chat</Button></div>
    <SearchInput label="Find a chat" placeholder="Find a chat" value={query} onInput={event => setQuery(event.currentTarget.value)} />
    <div className="pc-assistant-chat-panel__list"><ChatList assistant={assistant} grouped query={query} /></div>
    {kept && <p className="pc-assistant-chats__note">Chats are kept {kept}.</p>}
  </nav>;
}

/** Where the chat runs, how full it is, and what it can read, in the full view's right panel. */
export function DetailsPanel({ assistant }: { assistant: Assistant }) {
  return <aside id="assistant-details-panel" className="pc-assistant-details-panel" aria-label="This chat">
    <RunsOnColumn assistant={assistant}><ContextMeter assistant={assistant} /></RunsOnColumn>
  </aside>;
}

/**
 * A panel that goes away while it has focus hands it on: the chats to their menu in the header, the details to their
 * toggle, else the composer. Shown again from that menu, the chats take focus back.
 */
export function useFocusAcrossPanels(assistant: Assistant, shown: { chats: boolean; details: boolean }) {
  const was = useRef(shown), had = useRef<"chats" | "details" | "menu" | null>(null);
  useLayoutEffect(() => {
    const note = () => {
      const at = document.activeElement;
      had.current = at?.closest("#assistant-chats-panel") ? "chats" : at?.closest("#assistant-details-panel") ? "details" : at?.closest(".pc-aurora__lead .pc-assistant-chats") ? "menu" : null;
    };
    document.addEventListener("focusin", note);
    return () => document.removeEventListener("focusin", note);
  }, []);
  useLayoutEffect(() => {
    const before = was.current; was.current = shown;
    const lost = had.current, surface = assistant.surface.current;
    if (!lost || (document.activeElement && document.activeElement !== document.body)) return;
    const focus = (...targets: (HTMLElement | null | undefined)[]) => { had.current = null; targets.find(Boolean)?.focus({ preventScroll: true }); };
    if (lost === "menu" && shown.chats && !before.chats) focus(surface?.querySelector<HTMLElement>("#assistant-chats-panel input"));
    else if (lost === "chats" && !shown.chats && before.chats) focus(surface?.querySelector<HTMLElement>(".pc-aurora__lead .pc-assistant-chats > button"), surface?.querySelector<HTMLElement>('.pc-assistant-panel-toggle[aria-label="Show chats"]'), surface?.querySelector<HTMLElement>("[data-autofocus]"));
    else if (lost === "details" && !shown.details && before.details) focus(surface?.querySelector<HTMLElement>('.pc-assistant-panel-toggle[aria-label="Show chat details"]'), surface?.querySelector<HTMLElement>("[data-autofocus]"));
  });
}
