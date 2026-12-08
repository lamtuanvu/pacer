import { useEffect, useRef, useState } from "preact/hooks";

/** The longest a burst takes to show, whatever its size. */
const REVEAL_MAX_MS = 1000;
/** A small burst shows at least this fast (characters a millisecond), so a few words do not take the whole second. */
const MIN_CHARS_PER_MS = 0.6;
const reduced = () => typeof window !== "undefined" && !!window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;

/**
 * How much of each answer has been shown, by item id, for this page. The sheet and the full view draw the same answer
 * in turn, and an answer drawn again (another view, coming back to the page) continues from what was shown, never
 * from empty. Only the newest few are kept.
 */
const revealed = new Map<string, number>();
/** A reset dropped this answer's text: the answer that follows is revealed from its start. */
export function forgetReveal(id: string): void {
  revealed.delete(id);
}
function remember(id: string, length: number): void {
  revealed.delete(id);
  revealed.set(id, length);
  if (revealed.size > 32) revealed.delete(revealed.keys().next().value!);
}

/**
 * The part of a live answer to show now. An agent can send its answer in bursts (Claude Code sends the text it writes after
 * a tool call all at once), so text that arrives faster than it can be read is shown over at most about a second, the
 * way it was written. An answer that was finished when it was first drawn, reduced motion and the still preference show
 * everything at once, and turning the still preference on mid-way shows the rest at once. A live answer drawn again on
 * this page continues from what was shown; one this page has not shown yet (after a reload, or in a new window) is
 * revealed from its start, within the same second.
 */
export function useReveal(id: string, text: string, live: boolean, still: boolean): string {
  const [, redraw] = useState(0);
  const shown = useRef(revealed.get(id) ?? (live ? 0 : text.length));
  const target = useRef(text);
  const calm = useRef(still);
  const frame = useRef(0);
  const deadline = useRef(0);
  target.current = text;
  calm.current = still;
  if (shown.current > text.length) shown.current = text.length;
  useEffect(() => () => { cancelAnimationFrame(frame.current); frame.current = 0; }, []);
  useEffect(() => {
    if (shown.current >= text.length) { remember(id, shown.current); return; }
    if (still || reduced()) { cancelAnimationFrame(frame.current); frame.current = 0; shown.current = text.length; remember(id, text.length); redraw(n => n + 1); return; }
    // New text: everything still hidden shows within the next second.
    deadline.current = performance.now() + REVEAL_MAX_MS;
    if (frame.current) return;
    let last = performance.now();
    const step = (now: number) => {
      const left = target.current.length - shown.current;
      if (left <= 0) { frame.current = 0; return; }
      const dt = now - last, remaining = deadline.current - now;
      let next = calm.current || reduced() || remaining <= dt ? target.current.length
        : shown.current + Math.max(1, Math.ceil(dt * Math.max(left / remaining, MIN_CHARS_PER_MS)));
      // Never cut between the two halves of a character.
      const code = target.current.charCodeAt(next - 1);
      if (code >= 0xd800 && code <= 0xdbff) next++;
      shown.current = Math.min(next, target.current.length);
      remember(id, shown.current);
      last = now;
      redraw(n => n + 1);
      frame.current = requestAnimationFrame(step);
    };
    frame.current = requestAnimationFrame(step);
  }, [id, text, still]);
  return text.slice(0, shown.current);
}
