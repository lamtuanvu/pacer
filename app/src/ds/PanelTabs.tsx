import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { Button, IconButton } from "./Button";
import { CountBadge } from "./CountBadge";
import { Icon, type IconName } from "./icons";
import { Tabs } from "./Patterns";

/** `badgeLabel` names what the badge counts, singular and plural ("unread message"/"unread messages"); it defaults to items. */
export interface PanelTab { id: string; label: string; icon?: IconName; badge?: number; badgeLabel?: readonly [string, string];
  /** When tabs must drop out, the ones with the lowest number stay longest (the selected tab always stays); default: the tab's place in the list. The strip keeps the list's order. */
  keep?: number }
const content = (tab: PanelTab) => <>{tab.icon && <Icon name={tab.icon} />}<span className="pc-panel-tabs__label">{tab.label}</span>
  {!!tab.badge && <CountBadge count={tab.badge} label={(tab.badgeLabel ?? ["item", "items"])[tab.badge === 1 ? 0 : 1]} />}</>;

/**
 * Compact panel tablist. Tabs past maxVisible move into a "+N" menu, the ones with the highest `keep` (else the last in the list) first;
 * the selected tab always stays in the strip. The strip shows the tabs that stay in the order of the list.
 * With `id`, tab `id`s and `aria-controls` point at the consumer's panels: `<id>-<tab>-tab` and `<id>-<tab>-panel`.
 */
export function PanelTabs({ id, label, tabs, value, onChange, maxVisible = 4, compact = false }: {
  id?: string; label: string; tabs: readonly PanelTab[]; value: string; onChange: (id: string) => void; maxVisible?: number; compact?: boolean;
}) {
  const [menu, setMenu] = useState(false);
  const root = useRef<HTMLDivElement>(null), list = useRef<HTMLDivElement>(null), more = useRef<HTMLButtonElement>(null), wrap = useRef<HTMLDivElement>(null);
  // The tab picked from the menu: it takes focus once the consumer has made it the value (which may come a render later, through a slot).
  const focusPicked = useRef<string | null>(null);
  // A tab that does not fit whole moves into the menu: the strip shows fewer tabs until none is cut (never fewer than one).
  const [fit, setFit] = useState(maxVisible);
  const chosen = tabs.findIndex(tab => tab.id === value), max = Math.max(1, Math.min(maxVisible, fit));
  const stays = new Set(tabs.map((tab, i) => ({ i, rank: i === chosen ? -Infinity : tab.keep ?? i })).sort((a, b) => a.rank - b.rank || a.i - b.i).slice(0, max).map(x => x.i));
  const visible = tabs.filter((_, i) => stays.has(i));
  const hidden = tabs.filter(tab => !visible.includes(tab));
  const current = visible.some(tab => tab.id === value) ? value : visible[0]?.id;
  useEffect(() => {
    if (menu) { focusPicked.current = null; wrap.current?.querySelector<HTMLElement>('[role="menuitem"]')?.focus(); }
    else if (focusPicked.current !== null && focusPicked.current === value) {
      focusPicked.current = null;
      list.current?.querySelector<HTMLElement>('[aria-selected="true"]')?.focus();
    }
  }, [menu, value]);
  const ids = tabs.map(tab => tab.id + (tab.badge ?? "")).join("|");
  // Start again from the most that may show when the tabs, the choice or the width change; then shrink until nothing is clipped.
  useLayoutEffect(() => { setFit(maxVisible); }, [ids, value, maxVisible]);
  useLayoutEffect(() => {
    // The whole control, not the strip: the strip narrows when the menu button appears, which must not start the fit again.
    const outer = root.current;
    if (!outer || typeof ResizeObserver === "undefined") return;
    let width = -1;
    const observer = new ResizeObserver(() => { const now = outer.clientWidth; if (now !== width) { width = now; setFit(maxVisible); } });
    observer.observe(outer);
    return () => observer.disconnect();
  }, [maxVisible]);
  useLayoutEffect(() => {
    const strip = list.current;
    // A document with no layout (a test DOM) has nothing to measure.
    if (!strip || fit <= 1 || typeof strip.getBoundingClientRect !== "function") return;
    // A tab is cut when its right edge is past the strip's, or its label is ellipsized.
    const edge = strip.getBoundingClientRect().right;
    const cut = [...strip.querySelectorAll<HTMLElement>('[role="tab"]')].some(tab => tab.getBoundingClientRect().right > edge + 1)
      || [...strip.querySelectorAll<HTMLElement>(".pc-panel-tabs__label")].some(label => label.scrollWidth > label.clientWidth + 1);
    if (cut) setFit(fit - 1);
  });
  const close = () => { setMenu(false); more.current?.focus(); };
  return <div ref={root} className={compact ? "pc-panel-tabs pc-panel-tabs--compact" : "pc-panel-tabs"}>
    <div ref={list} className="pc-panel-tabs__list"><Tabs id={id} label={label} className="pc-panel-tabs__list" value={current ?? ""} onChange={onChange}
      options={visible.map(tab => ({ value: tab.id, label: content(tab), buttonProps: { title: tab.label } }))} /></div>
    {hidden.length > 0 && <div ref={wrap} className="pc-panel-tabs__more" onFocusOut={event => {
      if (!wrap.current?.contains(event.relatedTarget as Node | null)) setMenu(false);
    }}>
      <IconButton ref={more} size="sm" variant="quiet" aria-label={`+${hidden.length} more tabs`} aria-haspopup="menu" aria-expanded={menu}
        onClick={() => setMenu(!menu)}>+{hidden.length}</IconButton>
      {menu && <div role="menu" aria-label={`More ${label}`} className="pc-panel-tabs__menu" onKeyDown={event => {
        const items = [...wrap.current!.querySelectorAll<HTMLElement>('[role="menuitem"]')];
        const at = items.indexOf(document.activeElement as HTMLElement);
        const next = event.key === "ArrowDown" ? (at + 1) % items.length : event.key === "ArrowUp" ? (at + items.length - 1) % items.length
          : event.key === "Home" ? 0 : event.key === "End" ? items.length - 1 : undefined;
        if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); close(); }
        else if (next !== undefined) { event.preventDefault(); items[next]!.focus(); }
      }}>
        {hidden.map(tab => <Button key={tab.id} size="sm" variant="quiet" role="menuitem" tabIndex={-1}
          onClick={() => { focusPicked.current = tab.id; setMenu(false); onChange(tab.id); }}>{content(tab)}</Button>)}
      </div>}
    </div>}
  </div>;
}
