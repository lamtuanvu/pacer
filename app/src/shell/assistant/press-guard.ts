import { useEffect, useRef, useState } from "preact/hooks";

/** How long a prompt must have been still, with nobody pressing anything in it, before a press on a button counts. */
export const SETTLE_MS = 600;

/**
 * Keeps a press meant for one prompt from answering the next one, which appears in the same place. A button acts only on
 * a press (pointer or key) that began on this `subject` after it had settled. A press that comes too early is ignored
 * and starts the wait again, so a double click, steady clicking or a held Enter never reaches the new prompt.
 */
export function usePressGuard(subject: string) {
  const [ready, setReady] = useState<string | null>(null), [early, setEarly] = useState(0);
  const settled = ready === subject;
  /** The subject the last press began on; "" for one that does not count, null when none has been seen. */
  const began = useRef<string | null>(null);
  useEffect(() => {
    if (settled) return;
    const timer = setTimeout(() => setReady(subject), SETTLE_MS);
    return () => clearTimeout(timer);
  }, [subject, settled, early]);
  const press = (counts: boolean) => { began.current = settled && counts ? subject : ""; if (!settled) setEarly(n => n + 1); };
  const onButton = (event: Event) => event.target instanceof Element && !!event.target.closest("button");
  return {
    settled,
    handlers: {
      onPointerDownCapture: () => press(true),
      onKeyDownCapture: (event: KeyboardEvent) => {
        if ((event.key !== "Enter" && event.key !== " ") || !onButton(event)) return;
        press(!event.repeat);
        if (event.repeat) event.preventDefault();
      },
      onClickCapture: (event: MouseEvent) => {
        if (!onButton(event)) return;
        // Assistive technology may click without a press: then only the settled prompt counts.
        const counts = began.current === null ? settled : began.current === subject;
        began.current = null;
        if (!counts) { event.preventDefault(); event.stopPropagation(); }
      },
    },
  };
}
