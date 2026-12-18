import { useUniqueId as useId } from './useUniqueId';
import { cloneElement, type VNode } from "preact";
import { createPortal } from "preact/compat";
import { useLayoutEffect, useRef, useState } from "preact/hooks";
import { Kbd } from "./Kbd";

/** Body-level overlay; hover or focus (not the focus a click leaves) opens it, and leaving, blur or Escape dismisses it. */
export function Tooltip({ text, shortcut, children }: { text: string; shortcut?: string; children: VNode<Record<string, unknown>> }) {
  const id = `tip-${useId()}`;
  const [open, setOpen] = useState(false);
  const trigger = useRef<HTMLSpanElement>(null);
  const bubble = useRef<HTMLSpanElement>(null);
  const hovered = useRef(false);
  const focused = useRef(false);
  const dismissed = useRef(false);
  const pressed = useRef(false);
  const sync = () => setOpen(!dismissed.current && (hovered.current || focused.current));

  useLayoutEffect(() => {
    if (!open) return;
    const place = () => {
      const anchor = trigger.current?.getBoundingClientRect();
      const tip = bubble.current;
      if (!anchor || !tip) return;
      // The DS owns spacing; only measured viewport geometry becomes a transform.
      const gap = parseFloat(getComputedStyle(tip).getPropertyValue("--space-2"));
      const { width, height } = tip.getBoundingClientRect();
      const right = anchor.right + gap;
      const left = right + width <= window.innerWidth - gap ? right : anchor.left - gap - width;
      const x = Math.max(gap, Math.min(left, window.innerWidth - gap - width));
      const y = Math.max(gap, Math.min(anchor.top + (anchor.height - height) / 2, window.innerHeight - gap - height));
      tip.style.transform = `translate(${x}px, ${y}px)`;
    };
    place();
    const observer = new ResizeObserver(place);
    observer.observe(trigger.current!);
    observer.observe(bubble.current!);
    window.addEventListener("resize", place);
    window.addEventListener("scroll", place, true);
    return () => {
      observer.disconnect();
      window.removeEventListener("resize", place);
      window.removeEventListener("scroll", place, true);
    };
  }, [open, text, shortcut]);

  const content = <span ref={bubble} role="tooltip" id={id} className="pc-tooltip__bubble" hidden={!open}>{text}{shortcut && <Kbd size="sm">{shortcut}</Kbd>}</span>;
  const describedBy = [children.props["aria-describedby"], id].filter(Boolean).join(" ");
  return <span ref={trigger} className="pc-tooltip"
    onMouseEnter={() => { dismissed.current = false; hovered.current = true; sync(); }} onMouseLeave={() => { hovered.current = false; sync(); }}
    // Focus shows it, unless a press of the pointer put it there: then the bubble goes when the pointer leaves, as after a hover.
    // A press only counts until it ends: where a press does not focus the button (WebKit), keyboard focus later still shows it.
    onPointerDown={() => { pressed.current = true; }} onPointerUp={() => { pressed.current = false; }} onPointerCancel={() => { pressed.current = false; }}
    onFocusIn={() => { dismissed.current = false; focused.current = !pressed.current; sync(); }} onFocusOut={() => { focused.current = false; pressed.current = false; sync(); }}
    // Escape with the bubble shown dismisses only the bubble; with none shown it reaches whatever owns Escape around it.
    onKeyDown={e => { if (e.key === "Escape" && open) { e.preventDefault(); e.stopPropagation(); dismissed.current = true; setOpen(false); } }}>
    {cloneElement(children, { "aria-describedby": describedBy })}
    {open ? createPortal(content, document.body) : content}
  </span>;
}
