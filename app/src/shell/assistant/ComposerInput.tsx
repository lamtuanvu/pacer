import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { FileChip } from "../../ds/Composer";
import { TextInput } from "../../ds/Controls";
import { useDensity } from "../../ds/Density";
import { suggestionId } from "../../ds/SuggestionList";
import type { Assistant } from "./engine";
import { MentionMenu, useMentions } from "./MentionMenu";
import { SlashMenu, slashCommands } from "./SlashMenu";
import { matchCommands, pillKey, tokenAt, withoutToken, type Pill } from "./menus";

const LIST = "assistant-suggestions";

/**
 * The question's field with the draft's mentions above it. Typing "/" or "@" opens a menu over it; the field keeps the
 * focus and stays the only place keys go (the ARIA combobox pattern). A menu follows what the user types, never text put
 * back into the field, so a question that comes back after a failed ask opens none.
 */
export function ComposerInput({ assistant }: { assistant: Assistant }) {
  const { text, mentions, available, drafting } = assistant, touch = useDensity() === "touch";
  const input = useRef<HTMLInputElement>(null), caretAfter = useRef<number | null>(null), enterHeld = useRef(false);
  // Where the caret was at the user's last key or click, and the text it was in. Null while a composition runs or the field is not in use.
  const [typed, setTyped] = useState<{ text: string; caret: number } | null>(null);
  // Escape closes the menu of one token, until that token is gone.
  const [closed, setClosed] = useState<string | null>(null);
  const [active, setActive] = useState<{ for: string; id: string } | null>(null);
  const note = () => { const el = input.current; setTyped(el && el.selectionStart !== null && el.selectionStart === el.selectionEnd ? { text: el.value, caret: el.selectionStart } : null); };

  const token = typed && typed.text === text ? tokenAt(text, typed.caret) : null, place = token && `${token.kind}:${token.from}`;
  // Text that came from elsewhere (sent, given back, another chat's) is not being typed. Only a change of the text decides:
  // in the full view this field can be drawn with what was just typed a moment before the engine's text has caught up.
  useEffect(() => { if (typed && typed.text !== text) setTyped(null); }, [text]);
  useEffect(() => { if (closed !== null && closed !== place) setClosed(null); }, [closed, place]);
  const open = token && closed !== place ? token : null;
  const commands = open?.kind === "command" ? matchCommands(slashCommands(assistant), open.query) : [];
  const found = useMentions(assistant, open?.kind === "mention" ? open.query : null);
  const rows = found.groups.flatMap(g => g.rows), ids = open?.kind === "command" ? commands.map(c => c.name) : rows.map(pillKey);
  // The highlight belongs to what is typed: it stays on its row as later results arrive around it.
  const turn = open ? `${place}:${open.query}` : "";
  const activeId = active?.for === turn && ids.includes(active.id) ? active.id : ids[0] ?? null;
  useLayoutEffect(() => { if (activeId !== null) setActive(now => now?.for === turn && ids.includes(now.id) ? now : { for: turn, id: activeId }); }, [turn, activeId]);
  useLayoutEffect(() => { const at = caretAfter.current; if (at === null) return; caretAfter.current = null; input.current?.focus({ preventScroll: true }); input.current?.setSelectionRange(at, at); }, [text, mentions]);

  const pick = (id: string) => {
    if (!open) return;
    if (open.kind === "command") {
      const command = commands.find(c => c.name === id);
      if (!command || command.blocked) return;
      setTyped(null); assistant.write(""); command.run();
      return;
    }
    const row = rows.find(r => pillKey(r) === id);
    if (!row) return;
    const rest = withoutToken(text, open);
    setTyped(null); caretAfter.current = rest.caret;
    assistant.setMentions([...mentions, { kind: row.kind, id: row.id, label: row.label }]); assistant.write(rest.text);
  };
  const remove = (pill: Pill) => { caretAfter.current = input.current?.selectionStart ?? 0; assistant.setMentions(mentions.filter(m => m !== pill)); };

  const onKeyDown = (event: KeyboardEvent) => {
    if (event.isComposing || event.keyCode === 229) return;
    const { key } = event, plain = !event.shiftKey && !event.metaKey && !event.ctrlKey && !event.altKey;
    // The Enter that chose something must not go on to send the question while it is held.
    if (key === "Enter" && enterHeld.current && event.repeat) { event.preventDefault(); return; }
    enterHeld.current = false;
    if (open && key === "Escape" && (ids.length || found.status)) { event.preventDefault(); event.stopPropagation(); setClosed(place); return; }
    if (activeId !== null && plain) {
      if (key === "ArrowDown" || key === "ArrowUp") {
        event.preventDefault();
        setActive({ for: turn, id: ids[(ids.indexOf(activeId) + (key === "ArrowDown" ? 1 : -1) + ids.length) % ids.length]! });
        return;
      }
      if (key === "Enter" || key === "Tab") {
        const blocked = open?.kind === "command" && !!commands.find(c => c.name === activeId)?.blocked;
        if (blocked && key === "Tab") return;
        event.preventDefault(); enterHeld.current = key === "Enter";
        pick(activeId);
        return;
      }
    }
    const el = input.current;
    // Holding Backspace to clear the text stops at the mentions.
    if (key === "Backspace" && !event.repeat && mentions.length && el?.selectionStart === 0 && el.selectionEnd === 0) { event.preventDefault(); remove(mentions[mentions.length - 1]!); }
  };
  return <>
    {open?.kind === "command" && commands.length > 0 && <SlashMenu id={LIST} commands={commands} activeId={activeId} onActive={id => setActive({ for: turn, id })} onPick={pick} />}
    {open?.kind === "mention" && <MentionMenu id={LIST} found={found} activeId={activeId} onActive={id => setActive({ for: turn, id })} onPick={pick} />}
    {mentions.length > 0 && <ul className="pc-assistant-mentions" aria-label="Mentions in this question">{mentions.map(pill => <li key={pillKey(pill)} onKeyDown={event => { if (event.key === "Backspace" || event.key === "Delete") { event.preventDefault(); remove(pill); } }}>
      <FileChip removeLabel={`Remove ${pill.label}`} onRemove={() => remove(pill)}><span className="pc-file-chip__name" title={pill.label}>{pill.label}</span></FileChip>
    </li>)}</ul>}
    <TextInput ref={input} id="assistant-draft" disabled={!available && !text && !drafting} aria-describedby={!available ? "assistant-unavailable-reason" : undefined} data-autofocus value={text} aria-label="Ask pacer" placeholder={touch ? "Ask pacer. @ to mention, / for commands" : "Ask about your tasks, dispatch or budget. @ to mention, / for commands"}
      role="combobox" aria-autocomplete="list" aria-haspopup="listbox" aria-expanded={activeId !== null} aria-controls={activeId !== null ? LIST : undefined} aria-activedescendant={activeId !== null ? suggestionId(LIST, activeId) : undefined} autoComplete="off"
      onInput={event => { assistant.write(event.currentTarget.value); if ((event as unknown as InputEvent).isComposing) setTyped(null); else note(); }}
      onCompositionStart={() => setTyped(null)} onCompositionEnd={note} onClick={note} onBlur={() => setTyped(null)}
      onKeyUp={event => { if (!event.isComposing && ["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) note(); if (event.key === "Enter") enterHeld.current = false; }} onKeyDown={onKeyDown} />
  </>;
}

/** Starts a mention from a button: an "@" at the end of the draft, as if typed there. */
export function startMention(root: ParentNode | null) {
  const el = root?.querySelector<HTMLInputElement>("#assistant-draft");
  if (!el || el.disabled) return;
  el.focus({ preventScroll: true });
  el.value += el.value && !/\s$/.test(el.value) ? " @" : "@";
  el.dispatchEvent(new Event("input", { bubbles: true }));
}
