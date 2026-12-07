import { useState } from "preact/hooks";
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

/** The assistant's full view (AssistantFull board): the conversation the sheet shows, with the chats in the frame's left panel. Where that is closed or there is no room for it, the chats are a menu in the head. */
export function AssistantScreen({ assistant, narrow, back }: { assistant: Assistant; narrow: boolean; back: string }) {
  const { title, pending, fork, forking } = assistant;
  const panel = useFrame()?.sessions;
  return <>
  <FrameSlot name="left"><ChatColumn assistant={assistant} /></FrameSlot>
  <div className={narrow || !panel ? "pc-assistant-page pc-assistant-page--narrow" : "pc-assistant-page"}>
    <div className="pc-assistant-page__chat">
      <header className="pc-assistant-page__head">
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
