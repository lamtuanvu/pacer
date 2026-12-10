/** The phone toolbar's View menu (board CanvasPhone): zoom, Comment mode, theme, viewport and Turn on/off, in one menu. */
import { useEffect, useRef, useState } from "preact/hooks";
import type { ComponentChildren } from "preact";
import { Button, IconButton } from "../../ds/Button";
import { SegmentedControl } from "../../ds/Patterns";
import { Switch } from "../../ds/Controls";

export interface ViewMenuProps {
  /** Zoom controls; null while there is no stage to zoom. */
  zoom: { pct: number; canOut: boolean; canIn: boolean; onOut: () => void; onIn: () => void; onFit: () => void } | null;
  comment: { on: boolean; onChange: (on: boolean) => void } | null;
  theme: { value: "light" | "dark"; onChange: (value: "light" | "dark") => void } | null;
  viewport: { label: string; value: string; options: { value: string; label: ComponentChildren }[]; onChange: (value: string) => void } | null;
  /** Compare the built screen with its board (only while a built screen exists). */
  show: { value: "boards" | "compare"; onChange: (value: "boards" | "compare") => void } | null;
  /** Turn on / turn off the check kind: always last, and apart from the rest. */
  kind: { title: string; on: boolean; onClick: () => void } | null;
  /** The View button, so a dialog opened from the menu can return focus to it. */
  triggerRef?: { current: HTMLButtonElement | null };
  /** Called when the menu was open and its toolbar group went away (the toolbar widened): the menu is closed and the caller moves focus on. */
  onHidden?: () => void;
}

/**
 * Opens under its button, closes on Escape (focus returns to the button), on a choice that leaves the screen, on a pointer press
 * outside and when focus moves to a known element outside. Like the project picker, a focus move to nowhere does not close it
 * (Safari and WKWebView do not focus a button on click).
 */
export function ViewMenu(p: ViewMenuProps) {
  const [open, setOpen] = useState(false);
  const wrap = useRef<HTMLDivElement>(null), trigger = useRef<HTMLButtonElement>(null), menu = useRef<HTMLDivElement>(null);
  const close = (focus = true) => { setOpen(false); if (focus) trigger.current?.focus(); };
  useEffect(() => {
    if (!open || typeof document === "undefined") return;
    const outside = (e: Event) => { if (!wrap.current?.contains(e.target as Node | null)) close(false); };
    document.addEventListener("pointerdown", outside, true);
    // Entering the menu puts focus on its first control.
    menu.current?.querySelector<HTMLElement>("button:not(:disabled),input:not(:disabled)")?.focus();
    return () => document.removeEventListener("pointerdown", outside, true);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- close only resets local state
  }, [open]);
  // The desktop toolbar shows this menu only while it is narrow: if it widens while the menu is open, close it rather than leave it open in a hidden group.
  useEffect(() => {
    if (!open || typeof ResizeObserver === "undefined" || !wrap.current) return;
    const observer = new ResizeObserver(() => {
      const r = wrap.current?.getBoundingClientRect?.();
      if (r && r.width === 0 && r.height === 0) { setOpen(false); p.onHidden?.(); }
    });
    observer.observe(wrap.current);
    return () => observer.disconnect();
    // eslint-disable-next-line react-hooks/exhaustive-deps -- re-observe when the menu opens or closes
  }, [open]);
  return <div ref={wrap} className="cv-viewmenu" onKeyDown={e => { if (e.key === "Escape" && open) { e.stopPropagation(); close(); } }}
    onFocusOut={e => { const next = e.relatedTarget as Node | null; if (open && next && !wrap.current?.contains(next)) close(false); }}>
    <Button ref={(node: HTMLButtonElement | null) => { trigger.current = node; if (p.triggerRef) p.triggerRef.current = node; }} size="sm" className="cv-viewmenu__button" aria-expanded={open} aria-controls={open ? "cv-view-menu" : undefined} onClick={() => open ? close() : setOpen(true)}>
      View<svg viewBox="0 0 24 24" aria-hidden="true"><path d={open ? "M18 15l-6-6-6 6" : "M6 9l6 6 6-6"} /></svg>
    </Button>
    {open && <div ref={menu} id="cv-view-menu" className="cv-viewmenu__menu" role="group" aria-label="View">
      {p.zoom && <div className="cv-viewmenu__row" role="group" aria-label="Zoom">
        <span className="cv-label">Zoom</span>
        <IconButton size="sm" variant="quiet" aria-label="Zoom out (−)" disabled={!p.zoom.canOut} onClick={p.zoom.onOut}><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M5 12h14" /></svg></IconButton>
        <span className="cv-zoom" aria-hidden="true">{p.zoom.pct}%</span>
        <IconButton size="sm" variant="quiet" aria-label="Zoom in (+)" disabled={!p.zoom.canIn} onClick={p.zoom.onIn}><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M12 5v14M5 12h14" /></svg></IconButton>
      </div>}
      {p.zoom && <div className="cv-viewmenu__row cv-viewmenu__row--fit">
        <Button size="sm" aria-label="Fit width (0)" onClick={p.zoom.onFit}><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M4 12h16M8 8l-4 4 4 4M16 8l4 4-4 4" /></svg>Fit width</Button>
        <span className="cv-cap">fills the screen with the widest row; never below 30%</span>
      </div>}
      {p.comment && <div className="cv-viewmenu__row cv-viewmenu__row--comment">
        <label className="cv-viewmenu__switch"><strong>Comment mode</strong><span className="cv-cap" aria-hidden="true">{p.comment.on ? "On" : "Off"}</span>
          <Switch checked={p.comment.on} aria-label="Comment mode" onChange={e => p.comment!.onChange((e.currentTarget as HTMLInputElement).checked)} /></label>
      </div>}
      {p.theme && <div className="cv-viewmenu__row"><span className="cv-label" aria-hidden="true">Theme</span>
        <SegmentedControl checked label="Theme" value={p.theme.value} onChange={v => p.theme!.onChange(v as "light" | "dark")}
          options={[{ value: "light", label: "Light" }, { value: "dark", label: "Dark" }]} /></div>}
      {p.viewport && <div className="cv-viewmenu__row"><span className="cv-label" aria-hidden="true">Viewport</span>
        <SegmentedControl checked label={p.viewport.label} value={p.viewport.value} onChange={p.viewport.onChange} options={p.viewport.options} /></div>}
      {p.show && <div className="cv-viewmenu__row"><span className="cv-label" aria-hidden="true">Show</span>
        <SegmentedControl checked label="Show" value={p.show.value} onChange={v => p.show!.onChange(v as "boards" | "compare")}
          options={[{ value: "boards", label: "Boards" }, { value: "compare", label: "Compare" }]} /></div>}
      {p.kind && <><span className="cv-viewmenu__rule" aria-hidden="true" />
        <div className="cv-viewmenu__row cv-viewmenu__row--kind">
          <Button variant="quiet" onClick={() => { close(false); p.kind!.onClick(); }}>{p.kind.on ? `Turn off ${p.kind.title}` : `Turn on ${p.kind.title}`}</Button>
          <span className="cv-cap">{p.kind.on ? `Hides New design and Build` : `Shows New design and Build`}</span></div></>}
    </div>}
  </div>;
}
