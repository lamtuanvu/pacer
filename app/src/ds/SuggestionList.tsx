import type { ComponentChildren } from "preact";
import { useEffect, useRef } from "preact/hooks";

export interface Suggestion { id: string; content: ComponentChildren; /** Listed with its reason, but not for choosing. */ disabled?: boolean }
export interface SuggestionGroup { title: string; options: Suggestion[] }

export const suggestionId = (list: string, id: string): string => `${list}-${id}`;

/**
 * The popup of suggestions over a text field that stays focused (role `combobox`): the field owns the keys and points at
 * the active option with `aria-activedescendant`; here the pointer moves and picks. Without options only the status line
 * shows, and there is no listbox for the field to expand. The field's owner announces the status: a region that appears
 * together with its text is not always read.
 */
export function SuggestionList({ id, label, groups, activeId, onActive, onPick, status, note }: {
  id: string; label: string; groups: SuggestionGroup[]; activeId: string | null; onActive: (id: string) => void; onPick: (id: string) => void; status?: string | null; note?: string;
}) {
  const root = useRef<HTMLDivElement>(null), any = groups.some(g => g.options.length);
  useEffect(() => { root.current?.querySelector('[aria-selected="true"]')?.scrollIntoView?.({ block: "nearest" }); }, [activeId]);
  // A press in here never takes focus from the field.
  return <div ref={root} className="pc-suggest" onMouseDown={event => event.preventDefault()}>
    {any && <div id={id} role="listbox" aria-label={label} className="pc-suggest__list">{groups.map(group => <div key={group.title} role="group" aria-label={group.title} className="pc-suggest__group">
      <span className="pc-suggest__heading" aria-hidden="true">{group.title}</span>
      {group.options.map(option => <div key={option.id} id={suggestionId(id, option.id)} role="option" aria-selected={option.id === activeId} aria-disabled={option.disabled ? true : undefined} className="pc-suggest__option"
        onMouseMove={() => { if (option.id !== activeId) onActive(option.id); }} onClick={() => onPick(option.id)}>{option.content}</div>)}
    </div>)}</div>}
    <p className="pc-suggest__note" hidden={!status}>{status}</p>
    {note && any && <p className="pc-suggest__note">{note}</p>}
  </div>;
}
