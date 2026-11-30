/** Pure layout budget for the answer overlay: choices must fit or answering is refused. */

/** Inner wrap width for the answer question body: the box is capped at 72 columns. */
export function answerQuestionWrapWidth(terminalWidth: number): number {
  return Math.max(8, Math.min(terminalWidth, 72) - 4);
}

export interface AnswerFitInput {
  phase: "choose" | "note" | "text";
  mode: "yes_no" | "single" | "multi" | "text" | "approve_revise";
  /** Number of option rows (0 for empty single/multi). */
  optionsLength: number;
  hasRecommended: boolean;
  hasError: boolean;
  /** Theme.plain boxes have a title row and no bottom border. */
  plain: boolean;
  /** Body rows available for the overlay (terminal height minus frame chrome). */
  bodyHeight: number;
}

/** Rows reserved under the scrollable question for choices / text input / hints. */
export function answerFooterRows(input: Pick<AnswerFitInput, "phase" | "mode" | "optionsLength" | "hasRecommended" | "hasError">): number {
  if (input.phase === "text" || input.phase === "note") {
    // blank, label, input, counter, optional error, blank, hint
    return 1 + 3 + (input.hasError ? 1 : 0) + 1 + 1;
  }
  if (input.mode === "yes_no") {
    // blank, Yes/No row, optional muted recommended, optional error, blank, hint
    return 1 + 1 + (input.hasRecommended ? 1 : 0) + (input.hasError ? 1 : 0) + 1 + 1;
  }
  // blank, each option (or at least one empty-hint line), optional error, blank, hint
  const options = Math.max(1, input.optionsLength);
  return 1 + options + (input.hasError ? 1 : 0) + 1 + 1;
}

/** True when the answer overlay can draw its choices (or text input) inside `bodyHeight`. */
export function answerOverlayFits(input: AnswerFitInput): boolean {
  const chrome = input.plain ? 1 : 2;
  const header = input.hasRecommended ? 1 : 0;
  return chrome + header + answerFooterRows(input) <= input.bodyHeight;
}
