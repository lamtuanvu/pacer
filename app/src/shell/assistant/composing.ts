import type { RefObject } from "preact";
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { keys } from "../../keys/instance";

/** How long an emptied draft still counts as typing: clearing the field is usually the start of retyping. */
const EMPTY_DRAFT_MS = 2000;

/**
 * Whether the user is in the middle of a draft, from the first key until it is sent, left empty for a moment, or the
 * sheet closes. A proposal does not take the composer away meanwhile.
 */
export function useDrafting(open: boolean) {
  const [drafting, setDrafting] = useState(false);
  const timer = useRef<ReturnType<typeof setTimeout>>();
  const end = useCallback(() => { clearTimeout(timer.current); setDrafting(false); }, []);
  const typed = useCallback((value: string) => {
    clearTimeout(timer.current); setDrafting(true);
    if (!value) timer.current = setTimeout(() => setDrafting(false), EMPTY_DRAFT_MS);
  }, []);
  useEffect(() => { if (!open) end(); }, [open, end]);
  useEffect(() => () => clearTimeout(timer.current), []);
  return { drafting, typed, end };
}

/**
 * While the sheet is open, keys pressed in it are its own: no page shortcut sees them. That includes keys that land on
 * nothing because the control that had focus in the sheet was just removed or disabled. Returns whether the user was
 * last in the sheet.
 */
export function useSheetKeys(layer: { readonly current: HTMLElement | null }, open: boolean): RefObject<boolean> {
  const inSheet = useRef(false);
  useLayoutEffect(() => {
    if (!open) return;
    // The full view's chats are in the frame's side panel, apart from the page itself.
    const inside = (target: unknown) => target instanceof Element && !!(layer.current?.contains(target) || target.closest("[data-assistant-chats]"));
    const nothing = (target: unknown) => target === document.body || target === document.documentElement || target === document;
    const note = (event: Event) => { inSheet.current = inside(event.target); };
    inSheet.current = inside(document.activeElement);
    document.addEventListener("focusin", note, true);
    document.addEventListener("pointerdown", note, true);
    const release = keys.claim(target => inside(target) || (inSheet.current && nothing(target)));
    return () => { release(); inSheet.current = false; document.removeEventListener("focusin", note, true); document.removeEventListener("pointerdown", note, true); };
  }, [open]);
  return inSheet;
}
