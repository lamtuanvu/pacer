import { SuggestionList } from "../../ds/SuggestionList";
import type { Assistant } from "./engine";
import type { Command } from "./menus";

/** pacer's own commands for the chat on screen. Commands an agent reports are never listed. */
export function slashCommands(a: Assistant): Command[] {
  return [
    { name: "new", what: "Start a new chat", blocked: a.conversationId || a.turns.length || a.pending ? null : "This is already a new chat.", run: a.newChat },
    { name: "summarise", what: "Shorten older turns to free up context", blocked: a.summariseBlocked, run: () => void a.summarise() },
    { name: "scope", what: "Change what this chat looks at", blocked: null, run: () => a.scopeButton.current?.focus() },
    { name: "fork", what: "Copy this chat and continue from here", blocked: a.forking ? "It is being copied now." : a.fork ? null : a.conversationId ? a.chatLoad ? "This chat is still loading." : "This pacer service cannot copy a chat." : "There is nothing to copy yet.", run: () => void a.fork?.() },
    { name: "resume", what: "Open an earlier chat", blocked: null, run: a.openChats },
  ];
}

export function SlashMenu({ id, commands, activeId, onActive, onPick }: { id: string; commands: Command[]; activeId: string | null; onActive: (id: string) => void; onPick: (id: string) => void }) {
  return <SuggestionList id={id} label="Commands" activeId={activeId} onActive={onActive} onPick={onPick} groups={[{ title: "This chat", options: commands.map(c => ({
    id: c.name, disabled: !!c.blocked, content: <><code className="pc-suggest__code">/{c.name}</code><span className="pc-suggest__what">{c.what}{c.blocked && <span className="pc-suggest__why">{c.blocked}</span>}</span></>,
  })) }]} />;
}
