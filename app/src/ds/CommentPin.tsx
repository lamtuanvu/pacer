import type { JSX } from "preact";
import { forwardRef } from "preact/compat";
import { classNames as classes } from "./classNames";

export interface CommentPinProps extends Omit<JSX.ButtonHTMLAttributes<HTMLButtonElement>, "label"> {
  /** What the pin shows: a number, or a plus for a comment being written. */
  label: string | number;
  tone?: "open" | "addressed" | "resolved" | "new";
  /** The element the comment pointed at is gone. */
  changed?: boolean;
  /** Several comments in one pin. */
  several?: boolean;
  selected?: boolean;
}
/** A comment's pin: a button on a canvas, or with no `onClick` a decorative copy beside the comment's text. */
export const CommentPin = forwardRef<HTMLButtonElement, CommentPinProps>(function CommentPin({ label, tone = "open", changed, several, selected, className, onClick, ...rest }, ref) {
  const name = classes("pc-comment-pin", `pc-comment-pin--${tone}`, changed && "pc-comment-pin--changed", several && "pc-comment-pin--several", selected && "is-selected", className);
  const mark = changed ? "!" : tone === "addressed" || tone === "resolved" ? "✓" : null;
  const face = <><span aria-hidden="true">{label}</span>{mark && <span className="pc-comment-pin__mark" aria-hidden="true">{mark}</span>}</>;
  return onClick ? <button {...rest} ref={ref} type="button" aria-pressed={!!selected} className={name} onClick={onClick}>{face}</button>
    : <span className={name} aria-hidden="true">{face}</span>;
});
