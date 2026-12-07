import { useEffect, useRef, useState } from "preact/hooks";
import { isMacPlatform } from "../../keys/commands";
import { AgentMark } from "../../ds/AgentMark";
import { Alert } from "../../ds/Alert";
import { AuroraAvatar } from "../../ds/AuroraSheet";
import { Button } from "../../ds/Button";
import { Icon } from "../../ds/icons";
import { answeredBy, chatGroups, chatLine, useCandidates, type Chat } from "./chats";
import type { Assistant } from "./engine";

/** "for 30 days, on this Mac", once the service has said how long. */
export const keptFor = (assistant: Assistant): string | null => {
  const days = assistant.status?.retention?.days;
  return days ? `for ${days} ${days === 1 ? "day" : "days"}, on this ${isMacPlatform() ? "Mac" : "computer"}` : null;
};

/** The chats, newest first: the mark of the account that answered last, the title, and when, or that it is answering now. */
export function ChatList({ assistant, grouped = false, query = "", onChosen }: { assistant: Assistant; grouped?: boolean; query?: string; onChosen?: () => void }) {
  const { chats, status } = assistant, now = Date.now() / 1000;
  const candidates = useCandidates(assistant.api, true, status?.account);
  useEffect(() => { chats.list(); }, []);
  const failed = chats.error && <Alert tone="error" title="Could not load your chats"><Button size="sm" onClick={chats.list}>Try again</Button></Alert>;
  // The rows wait for their marks, so none changes its mark under the reader.
  if (!chats.rows || !candidates) return failed || <p className="pc-assistant-chats__note" role="status">Loading chats…</p>;
  const wanted = query.trim().toLowerCase(), found = wanted ? chats.rows.filter(chat => (chat.title ?? "").toLowerCase().includes(wanted)) : chats.rows;
  const list = (rows: Chat[]) => <ul className="pc-assistant-chats__list">{rows.map(chat => {
    const by = chat.account ? answeredBy(chat.account, candidates, status ?? undefined, assistant.executors, chat.backend) : null, current = chat.id === assistant.conversationId, title = chat.title ?? "Untitled chat";
    return <li key={chat.id}><Button variant="quiet" className="pc-assistant-chat" data-chat={chat.id} aria-current={current ? "true" : undefined} title={title} onClick={() => { void assistant.openChat(chat.id); onChosen?.(); }}>
      {by ? <AgentMark agent={by.agent} size={20} labelled={false} /> : <AuroraAvatar size="sm" />}
      <span className="pc-assistant-chat__text"><span className="pc-assistant-chat__title">{title}</span><span className="pc-assistant-chat__meta">{chatLine(chat, by?.name ?? null, now)}</span></span>
    </Button></li>;
  })}</ul>;
  return <>
    {failed}
    {!chats.rows.length ? !failed && <p className="pc-assistant-chats__note">No chats yet.</p> : !found.length ? <p className="pc-assistant-chats__note" role="status">{chats.more ? "No match in the chats shown." : "No chat matches."}</p>
      : grouped ? chatGroups(found, now).map(group => <div key={group.label} role="group" aria-label={group.label}><span className="pc-assistant-chats__group" aria-hidden="true">{group.label}</span>{list(group.chats)}</div>) : list(found)}
    {chats.more && <Button size="sm" variant="ghost" onClick={() => void chats.loadMore()}>Show older chats</Button>}
  </>;
}

/** The chat-title button and the panel of chats it opens (AssistantSheet2 board). */
export function ChatsMenu({ assistant, placement = "above", label }: { assistant: Assistant; placement?: "above" | "below"; /** Shown instead of the chat's title, where that is already in view. */ label?: string }) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null), panel = useRef<HTMLDivElement>(null);
  const shown = assistant.open || assistant.onPage;
  useEffect(() => { if (!shown) setOpen(false); }, [shown]);
  useEffect(() => {
    if (!open) return;
    panel.current?.focus({ preventScroll: true });
    const away = (event: Event) => { if (!root.current?.contains(event.target as Node)) setOpen(false); };
    document.addEventListener("pointerdown", away);
    return () => document.removeEventListener("pointerdown", away);
  }, [open]);
  // A row that had focus when the list was drawn in a new order has it still.
  const at = useRef<string>();
  useEffect(() => { if (open && at.current && document.activeElement === document.body) panel.current?.querySelector<HTMLElement>(`[data-chat="${CSS.escape(at.current)}"]`)?.focus(); });
  // The chat on screen takes focus once its row is drawn, unless the user has moved on inside the panel.
  useEffect(() => {
    if (open && document.activeElement === panel.current) (panel.current?.querySelector<HTMLElement>('[aria-current="true"]') ?? panel.current?.querySelector<HTMLElement>("[data-chat]"))?.focus();
  });
  const close = () => { setOpen(false); root.current?.querySelector<HTMLElement>("button[aria-haspopup]")?.focus(); };
  const chosen = () => { setOpen(false); assistant.focusEntry(); };
  const onKey = (event: KeyboardEvent) => {
    if (!open) return;
    if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); close(); return; }
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    const rows = Array.from(panel.current?.querySelectorAll<HTMLElement>("[data-chat]") ?? []), at = rows.indexOf(document.activeElement as HTMLElement), n = rows.length;
    rows[event.key === "Home" ? 0 : event.key === "End" ? n - 1 : at < 0 ? (event.key === "ArrowDown" ? 0 : n - 1) : (at + (event.key === "ArrowDown" ? 1 : -1) + n) % n]?.focus();
  };
  // As in the composer's menu: only a real focus target outside closes it (WebKit focuses no button on a click).
  const onBlur = (event: FocusEvent) => { const next = event.relatedTarget as Node | null; if (open && next && !root.current?.contains(next)) setOpen(false); };
  const kept = keptFor(assistant);
  return <div ref={root} className="pc-assistant-chats" data-placement={placement} data-assistant-chats={open ? "" : undefined} onKeyDown={onKey} onFocusIn={event => { at.current = (event.target as HTMLElement).dataset.chat; }} onFocusOut={onBlur}>
    <Button size="sm" className="pc-assistant-pill pc-assistant-pill--title" aria-label={`Chats: ${assistant.title}`} title={assistant.title} aria-haspopup="dialog" aria-expanded={open} onClick={() => setOpen(o => !o)}><Icon name="tasks" /><span>{label ?? assistant.title}</span></Button>
    {open && <div ref={panel} role="dialog" aria-label="Chats" tabIndex={-1} className="pc-assistant-chats__panel">
      <div className="pc-assistant-chats__head"><strong className="grow">Chats</strong><Button size="sm" onClick={() => { assistant.newChat(); chosen(); }}>New chat</Button></div>
      <div className="pc-assistant-chats__scroll"><ChatList assistant={assistant} onChosen={chosen} /></div>
      {kept && <p className="pc-assistant-chats__note">Kept {kept}.</p>}
    </div>}
  </div>;
}
