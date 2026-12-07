import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { AuroraAvatar, ConversationLog } from "../../ds/AuroraSheet";
import { Button, ButtonLink } from "../../ds/Button";
import { SearchInput } from "../../ds/Controls";
import { Icon } from "../../ds/icons";
import { Pill } from "../../ds/Pill";
import { FrameSlot, useFrame } from "../../shell/slots";
import { ChatList, ChatsMenu, keptFor } from "../../shell/assistant/ChatsMenu";
import { ChatMessages, suggestions } from "../../shell/assistant/ChatMessages";
import { Composer } from "../../shell/assistant/Composer";
import type { Assistant } from "../../shell/assistant/engine";
import { ContextMeter } from "../../shell/assistant/ContextMeter";
import { RunsOnColumn } from "../../shell/assistant/RunsOn";

/** The assistant's full view (AssistantFull board): the conversation the sheet shows, with the chats in the frame's left panel. Where that is closed or there is no room for it, the chats are a menu in the head. */
export function AssistantScreen({ assistant, narrow, back }: { assistant: Assistant; narrow: boolean; back: string }) {
  const { title, pending, fork, forking } = assistant;
  const panel = useFrame()?.sessions;
  const head = useChatFocus(!!panel?.open);
  return <>
  <FrameSlot name="left"><ChatColumn assistant={assistant} /></FrameSlot>
  {/* Narrow layouts have no right panel: the composer's agent pill opens the same choice there. */}
  <FrameSlot name="right"><RunsOnColumn assistant={assistant}><ContextMeter assistant={assistant} /></RunsOnColumn></FrameSlot>
  <div className={narrow || !panel ? "pc-assistant-page pc-assistant-page--narrow" : "pc-assistant-page"}>
    <div className="pc-assistant-page__chat">
      <header ref={head} className="pc-assistant-page__head">
        {!panel?.open && <ChatsMenu assistant={assistant} placement="below" label="Chats" />}
        <div className="pc-assistant-page__title"><h1 title={title}>{title}</h1>{pending && <Pill tone="info">Working</Pill>}</div>
        <div className="pc-assistant-page__actions">
        {fork && <Button size="sm" variant="ghost" busy={forking} title="Copy this chat into a new one" onClick={() => void fork()}>Fork chat</Button>}
        <ButtonLink size="sm" className="pc-assistant-pill" href={back} onClick={event => { if (!event.metaKey && !event.ctrlKey && !event.shiftKey && !event.altKey) assistant.openSheet(); }}><Icon name="back-to-sheet" />Back to sheet</ButtonLink>
        </div>
      </header>
      <ConversationLog className="pc-assistant-page__log" autoScroll={assistant.available} followKey={assistant.sent}><div className="pc-assistant-page__column"><ChatMessages assistant={assistant} /></div></ConversationLog>
      <div className="pc-assistant-page__foot"><div className="pc-assistant-page__column">
        {!assistant.rows.length && <div className="pc-aurora__chips">{suggestions(assistant)}</div>}
        <Composer assistant={assistant} />
      </div></div>
    </div>
  </div>
  </>;
}

/**
 * Keeps focus with the chats when the control that had it is drawn anew: a row stays focused when the list is put in a new
 * order, and closing or opening the panel from inside its chats moves focus to the menu that replaces it, or back.
 */
function useChatFocus(panelOpen: boolean) {
  const head = useRef<HTMLElement>(null), last = useRef<{ place: "column" | "menu"; chat?: string } | null>(null);
  useEffect(() => {
    // Where the user last put focus. A press on something that takes no focus puts it down; one on what has focus already does not.
    const note = (event: Event) => {
      const el = event.target instanceof Element ? event.target : null;
      const place = el?.closest(".pc-assistant-page__chats") ? "column" : el?.closest(".pc-assistant-page__head .pc-assistant-chats") ? "menu" : null;
      last.current = place && (event.type === "focusin" || el!.closest(":focus")) ? { place, chat: el!.closest<HTMLElement>("[data-chat]")?.dataset.chat } : null;
    };
    document.addEventListener("focusin", note); document.addEventListener("pointerdown", note, true);
    return () => { document.removeEventListener("focusin", note); document.removeEventListener("pointerdown", note, true); };
  }, []);
  useLayoutEffect(() => {
    const was = last.current;
    if (!was || (document.activeElement && document.activeElement !== document.body)) return;
    const column = document.querySelector<HTMLElement>(".pc-assistant-page__chats");
    if (panelOpen) ((was.place === "column" && was.chat && column?.querySelector<HTMLElement>(`[data-chat="${CSS.escape(was.chat)}"]`)) || column?.querySelector<HTMLElement>("input"))?.focus();
    else if (was.place === "column") head.current?.querySelector<HTMLElement>("button[aria-haspopup]")?.focus();
  });
  return head;
}

function ChatColumn({ assistant }: { assistant: Assistant }) {
  const [query, setQuery] = useState("");
  const kept = keptFor(assistant);
  return <nav className="pc-assistant-page__chats" aria-label="Chats" data-assistant-chats>
    <div className="pc-assistant-page__brand"><AuroraAvatar size="sm" /><span className="grow">Assistant</span><Button size="sm" onClick={() => { setQuery(""); assistant.newChat(); }}>New chat</Button></div>
    <SearchInput label="Find a chat" placeholder="Find a chat" value={query} onInput={event => setQuery(event.currentTarget.value)} />
    <div className="pc-assistant-page__list"><ChatList assistant={assistant} grouped query={query} /></div>
    {kept && <p className="pc-assistant-chats__note">Chats are kept {kept}.</p>}
  </nav>;
}
