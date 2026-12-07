import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { FileChip } from "../../ds/Composer";
import { TextInput } from "../../ds/Controls";
import { useDensity } from "../../ds/Density";
import { suggestionId } from "../../ds/SuggestionList";
import type { Assistant } from "./engine";
import { MentionMenu, useMentions } from "./MentionMenu";
import { SlashMenu, slashCommands } from "./SlashMenu";
import { matchCommands, keepSettled, pillKey, settleToken, tokenAt, wordAt, type Pill, type Settled } from "./menus";

const LIST = "assistant-suggestions";

/**
 * The question's field with the draft's mentions above it. Typing "/" or "@" opens a menu over it; the field keeps the
 * focus and stays the only place keys go (the ARIA combobox pattern). A menu follows what the user types, never text put
 * back into the field, so a question that comes back after a failed ask opens none.
 */
export function ComposerInput({ assistant }: { assistant: Assistant }) {
  const { mentions, available, drafting } = assistant, text = assistant.textNow(), touch = useDensity() === "touch";
  const input = useRef<HTMLInputElement>(null), caretAfter = useRef<number | null>(null), composing = useRef(false), settled = useRef<Settled[]>([]);
  // Where the caret was when the user last typed, and the text it was in: an input method's unfinished word counts. Null when that opens no menu.
  const [typed, setTyped] = useState<{ text: string; caret: number } | null>(null);
  // A menu is only hidden while the field is left (another window, another control): back in it, Enter still belongs to the unfinished word.
  const [away, setAway] = useState(false);
  // Escape closes the menu of one token, until that token is gone.
  const [closed, setClosed] = useState<string | null>(null);
  const [active, setActive] = useState<{ for: string; id: string } | null>(null);
  const tokenIn = (value: string, caret: number) => { const at = tokenAt(value, caret); return at?.kind === "mention" && settled.current.some(s => s.from === at.from && s.word === wordAt(value, at.from)) ? null : at; };
  const note = () => {
    const el = input.current, caret = el?.selectionEnd ?? null;
    setTyped(el && caret !== null && (composing.current || el.selectionStart === caret) ? { text: el.value, caret } : null);
  };

  const token = typed && typed.text === text ? tokenIn(text, typed.caret) : null, place = token && `${token.kind}:${token.from}`;
  // Moving the caret follows the open menu's word or leaves it; only typing opens a menu.
  const moved = () => {
    const el = input.current, at = el && el.selectionStart !== null && el.selectionStart === el.selectionEnd ? tokenAt(el.value, el.selectionStart) : null;
    if (at && at.kind === token?.kind && at.from === token.from) note(); else setTyped(null);
  };
  // Text that came from elsewhere (sent, given back, another chat's) is not being typed.
  useEffect(() => { if (typed && typed.text !== text) setTyped(null); }, [text]);
  useEffect(() => { if (closed !== null && closed !== place) setClosed(null); }, [closed, place]);
  const open = token && !away && closed !== place ? token : null;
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
    const el = input.current, { insert, caret } = settleToken(text, open, row.kind);
    assistant.setMentions([...mentions, { kind: row.kind, id: row.id, label: row.label }]);
    // A word still being composed is left to its input method.
    if (el && !composing.current) {
      el.focus({ preventScroll: true }); el.setSelectionRange(open.to, open.to);
      // Typed by the browser, so it can be undone; a value set by a script would also forget everything before it.
      if (insert && !document.execCommand("insertText", false, insert)) { caretAfter.current = caret; assistant.write(text.slice(0, open.to) + insert + text.slice(open.to)); }
      else el.setSelectionRange(caret, caret);
    }
    settled.current = [...settled.current, { from: open.from, word: wordAt(assistant.textNow(), open.from) }];
    setTyped(null);
  };
  const remove = (pill: Pill) => { caretAfter.current = input.current?.selectionStart ?? 0; assistant.setMentions(mentions.filter(m => m !== pill)); };

  const onKeyDown = (event: KeyboardEvent) => {
    const { key } = event;
    // A composition's own keys choose, send and close nothing, here or in the sheet.
    if (event.isComposing || event.keyCode === 229) {
      if (key === "Enter") event.preventDefault();
      if (key === "Enter" || key === "Escape") event.stopPropagation();
      return;
    }
    const plain = !event.shiftKey && !event.metaKey && !event.ctrlKey && !event.altKey;
    if (open && key === "Escape" && (ids.length || found.status)) { event.preventDefault(); event.stopPropagation(); setClosed(place); return; }
    // Nothing to choose yet: the question waits too. Escape is the way past a long search.
    if (open && key === "Enter" && activeId === null && found.searching) { event.preventDefault(); spendEnter(); return; }
    if (activeId !== null && (plain || key === "Enter")) {
      if (key === "ArrowDown" || key === "ArrowUp") {
        event.preventDefault();
        setActive({ for: turn, id: ids[(ids.indexOf(activeId) + (key === "ArrowDown" ? 1 : -1) + ids.length) % ids.length]! });
        return;
      }
      if (key === "Enter" || key === "Tab") {
        const blocked = open?.kind === "command" && !!commands.find(c => c.name === activeId)?.blocked;
        if (blocked && key === "Tab") return;
        event.preventDefault(); if (key === "Enter") spendEnter();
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
    <span className="sr-only" role="status">{found.searching ? "" : found.status}</span>
    {mentions.length > 0 && assistant.scope.kind === "task" && <p className="pc-assistant-mentions muted">This chat looks at one task, so pacer may not be able to read these.</p>}
    {mentions.length > 0 && <ul className="pc-assistant-mentions" aria-label="Mentions in this question">{mentions.map(pill => <li key={pillKey(pill)} onKeyDown={event => { if (event.key === "Backspace" || event.key === "Delete") { event.preventDefault(); remove(pill); } }}>
      <FileChip removeLabel={`Remove ${pill.label}`} onRemove={() => remove(pill)}><span className="pc-file-chip__name" title={pill.label}>{pill.label}</span></FileChip>
    </li>)}</ul>}
    <TextInput ref={input} id="assistant-draft" disabled={!available && !text && !drafting} aria-describedby={!available ? "assistant-unavailable-reason" : undefined} data-autofocus value={text} aria-label="Ask pacer" placeholder={touch ? "Ask pacer. @ to mention, / for commands" : "Ask about your tasks, dispatch or budget. @ to mention, / for commands"}
      role="combobox" aria-autocomplete="list" aria-haspopup="listbox" aria-expanded={activeId !== null} aria-controls={activeId !== null ? LIST : undefined} aria-activedescendant={activeId !== null ? suggestionId(LIST, activeId) : undefined} autoComplete="off"
      onInput={event => { const { value } = event.currentTarget; settled.current = keepSettled(settled.current, assistant.textNow(), value); assistant.write(value); note(); }}
      onCompositionStart={() => { composing.current = true; }} onCompositionEnd={() => { composing.current = false; note(); }} onClick={moved} onBlur={() => { composing.current = false; setAway(true); }} onFocus={() => setAway(false)}
      onKeyUp={event => { if (!event.isComposing && ["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) moved(); }} onKeyDown={onKeyDown} />
  </>;
}

/** This press of Enter has done its work: held on, it neither sends the question nor presses what has the focus next. */
function spendEnter() {
  const more = (event: KeyboardEvent) => {
    if (event.key === "Enter" && event.repeat) { event.preventDefault(); event.stopPropagation(); }
    else if (event.key === "Enter") { removeEventListener("keydown", more, true); removeEventListener("keyup", more, true); }
  };
  addEventListener("keydown", more, true); addEventListener("keyup", more, true);
}

/** Starts a mention from a button: an "@" at the end of the draft, as if typed there. */
export function startMention(root: ParentNode | null) {
  const el = root?.querySelector<HTMLInputElement>("#assistant-draft");
  if (!el || el.disabled) return;
  el.focus({ preventScroll: true });
  el.value += el.value && !/\s$/.test(el.value) ? " @" : "@";
  el.dispatchEvent(new Event("input", { bubbles: true }));
}
