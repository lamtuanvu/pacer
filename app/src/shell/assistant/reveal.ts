import { useEffect, useRef, useState } from "preact/hooks";

/** How fast a burst of text is shown: all that is hidden within about this many milliseconds, and never slower than... */
const REVEAL_MS = 700;
/** ...this many characters a millisecond, so the end of a long burst does not trail. */
const MIN_CHARS_PER_MS = 0.6;
const reduced = () => typeof window !== "undefined" && !!window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;

/**
 * The part of a live answer to show now. An agent can send its answer in bursts (Claude Code sends the text it writes after
 * a tool call all at once), so text that arrives faster than it can be read is shown over a fraction of a second, the way
 * it was written. An answer that was already there when it was first drawn, reduced motion and the still preference show
 * everything at once.
 */
export function useReveal(text: string, live: boolean, still: boolean): string {
  const [, redraw] = useState(0);
  const shown = useRef(live ? 0 : text.length);
  const target = useRef(text);
  const frame = useRef(0);
  target.current = text;
  if (shown.current > text.length) shown.current = text.length;
  useEffect(() => () => { cancelAnimationFrame(frame.current); }, []);
  useEffect(() => {
    if (shown.current >= text.length || frame.current) return;
    if (still || reduced()) { shown.current = text.length; redraw(n => n + 1); return; }
    let last = performance.now();
    const step = (now: number) => {
      const left = target.current.length - shown.current;
      if (left <= 0) { frame.current = 0; return; }
      let next = shown.current + Math.max(1, Math.ceil((now - last) * Math.max(left / REVEAL_MS, MIN_CHARS_PER_MS)));
      // Never cut between the two halves of a character.
      const code = target.current.charCodeAt(next - 1);
      if (code >= 0xd800 && code <= 0xdbff) next++;
      shown.current = Math.min(next, target.current.length);
      last = now;
      redraw(n => n + 1);
      frame.current = requestAnimationFrame(step);
    };
    frame.current = requestAnimationFrame(step);
  }, [text, still]);
  return text.slice(0, shown.current);
}
