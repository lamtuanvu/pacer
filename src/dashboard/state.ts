/** Navigation, selection and overlays for the TUI. Pure: keys become a new state and, at most, one effect. */
import type { Action, AttentionItem } from "../attention/types";
import type { ManagedStep } from "../view-model/managed-root";
import {
  encodeMultiAnswer,
  optionValueRejected,
  QUESTION_ANSWER_MAX,
  QUESTION_NOTE_MAX,
} from "./screens/answer-encoding";
import { wrap } from "./frame";
import { answerFooterRows, answerOverlayFits, answerQuestionWrapWidth } from "./screens/answer-overlay-fit";

export type ScreenId = "home" | "review" | "sessions" | "runs" | "settings" | "setup";
export const SCREEN_LABELS: Record<ScreenId, string> = { home: "Home", review: "Needs you", sessions: "Tasks", runs: "Runs", settings: "Settings", setup: "Setup" };
export const SCREEN_KEYS: Record<string, ScreenId> = { "1": "home", "2": "review", "3": "sessions", "4": "settings", "5": "setup", "6": "runs" };

/** What an action does. The controller executes effects; screens only describe them. */
export type Effect =
  | { type: "history-more" }
  /** `fallback`: managed dispatch.* steps run when the service refuses the action for managed work (view-model/managed-root). */
  /** `offer` is the attention item that offered the action, as the person saw it. */
  | { type: "action"; action: Action; fallback?: ManagedStep[]; offer?: AttentionItem }
  | { type: "navigate"; screen: ScreenId; id?: string; section?: string }
  | { type: "attach"; id: string; target: "here" | "terminal" | "tmux" }
  | { type: "prompt"; prompt: PromptSpec }
  | { type: "choose"; title: string; options: Act[] }
  | { type: "handoff"; argv: string[]; label: string }
  /** Controller flows that need a read before asking, such as an integration preview. */
  | { type: "flow"; name: string; params: Record<string, unknown> }
  | { type: "local"; label: string; run: () => void | Promise<void> }
  /** Open (`id`) or leave (`null`) the Runs screen's run view. */
  | { type: "run-view"; id: string | null }
  /** Structured question form (Runs screen). */
  | { type: "answer-form"; form: AnswerFormSpec };
export interface Act {
  label: string;
  effect: Effect;
  /** Destructive or consequential actions ask first (TD-6). */
  confirm?: Confirm;
  danger?: boolean;
  /** What the act is about, such as a task title; shown in a confirmation the TUI adds. */
  subject?: string;
}
/** A consent question. `alt` offers a second answer, such as "Change only" beside "Change and connect". */
export interface Confirm { title: string; body?: string[]; yes?: string; alt?: { key: string; label: string; act: Act };
  /** Enter cancels; only `y` goes ahead. */
  defaultNo?: boolean }
/** A selectable row. `primary` is the region's one primary action (UI-14); `keys` are screen keys such as x, b, a. */
export interface Item { id: string; primary?: Act; actions: Act[]; keys: Record<string, Act> }

export interface PromptSpec {
  title: string;
  label: string;
  help?: string;
  value?: string;
  required?: string;
  /** Client-side cap (e.g. run.answer 4000); refused before close. */
  maxLength?: number;
  submit(value: string): Effect | undefined;
}
export interface AnswerFormOption { value: string; label: string; note?: string }
export interface AnswerFormSpec {
  title: string;
  mode: "yes_no" | "single" | "multi" | "text" | "approve_revise";
  options: AnswerFormOption[];
  recommended?: string;
  /** Shown when options are empty (malformed single/multi); Esc closes. */
  emptyHint?: string;
  /** Nothing is chosen when the form opens: Enter alone never answers. */
  explicit?: boolean;
  submit(answer: string, note?: string): Effect;
}
export type Overlay =
  /** `scroll` is the first help row shown when the help is taller than the screen. */
  | { kind: "help"; scroll?: number }
  | { kind: "menu"; title: string; actions: Act[]; index: number }
  | { kind: "confirm"; title: string; body: string[]; yes: string; act: Act; alt?: Confirm["alt"]; defaultNo?: boolean }
  | { kind: "prompt"; spec: PromptSpec; value: string; error?: string; submitting?: boolean }
  | {
    kind: "answer";
    title: string;
    mode: AnswerFormSpec["mode"];
    options: AnswerFormOption[];
    recommended?: string;
    emptyHint?: string;
    selected: string[];
    note: string;
    index: number;
    /** approve_revise moves to a note line after choosing revise. */
    phase: "choose" | "note" | "text";
    /** First wrapped question row shown when the body is taller than the reserved area. */
    scroll?: number;
    error?: string;
    /** True while question.answer / run.answer is in flight — blocks double Enter. */
    submitting?: boolean;
    submit: AnswerFormSpec["submit"];
  };

export interface UiState {
  screen: ScreenId;
  /** Selected item id per screen; ids survive refreshes, unlike indexes. */
  selected: Partial<Record<ScreenId, string>>;
  /** Settings: section id, and whether the keys move within the section. */
  section: string;
  focus: "list" | "detail";
  /** Detail scroll for narrow drill-in and long detail panes. */
  scroll: number;
  scope: string | null;
  overlay: Overlay | null;
  /** When set on the Runs screen, the open run's id (tree view). */
  runView: string | null;
}
export const initialState = (screen: ScreenId = "home"): UiState => ({ screen, selected: {}, section: "planner", focus: "list", scroll: 0, scope: null, overlay: null, runView: null });

export interface KeyContext {
  /** Selectable rows of the visible list, in order. */
  items: Item[];
  tabs: ScreenId[];
  /** Settings sections, when on Settings. */
  sections?: string[];
  /** Body lines per page, for PgUp/PgDn. */
  page: number;
  /** Body rows available for overlays (terminal height minus frame chrome). */
  bodyHeight?: number;
  /** Terminal width; used to cap answer-overlay scroll at the wrapped question. */
  width?: number;
  /** Narrow layouts drill into a detail view. */
  wide: boolean;
  /** Screens with a detail pane. */
  hasDetail: boolean;
  repos: string[];
  /** Ops offered by the service; global keys whose ops are absent do nothing. */
  supports(op: string): boolean;
  /** The row selected when nothing is. */
  initial?: string;
}
export interface KeyResult { state: UiState; effect?: Effect; quit?: boolean; refresh?: boolean; act?: Act }

const index = (items: Item[], id: string | undefined) => Math.max(0, items.findIndex(i => i.id === id));
/** The selected row, else the screen's suggested row (such as the next setup step), else the first. */
export function selectedItem(state: UiState, items: Item[], initial?: string): Item | undefined {
  const id = state.selected[state.screen];
  if (id === "") return undefined; // explicitly nothing selected
  return items.find(i => i.id === id) ?? items.find(i => i.id === initial) ?? items[0];
}
const select = (state: UiState, items: Item[], i: number): UiState => {
  const item = items[Math.max(0, Math.min(items.length - 1, i))];
  return item ? { ...state, selected: { ...state.selected, [state.screen]: item.id }, scroll: 0 } : state;
};
const go = (state: UiState, screen: ScreenId): UiState => ({ ...state, screen, focus: "list", scroll: 0, overlay: null, runView: screen === "runs" ? state.runView : null });

/** Accept and reject verdicts, stops, removals, updates and danger-style service actions always confirm in the TUI, whichever
 * screen or menu offers them (TD-6). Acts that bring their own wording keep it. */
export function consequential(action: Action): boolean {
  return action.op === "task.review" && ["accept", "reject"].includes(String(action.params.verdict)) || action.op === "task.stop" || /\.remove$/.test(action.op) || action.op === "update.apply" || action.style === "danger";
}
const VERDICT_WORDS: Record<string, string> = { accept: "Accept", reject: "Reject" };
function guardConfirm(act: Act): Confirm | undefined {
  if (act.confirm || act.effect.type !== "action" || !consequential(act.effect.action)) return act.confirm;
  const { action } = act.effect, verdict = action.op === "task.review" ? VERDICT_WORDS[String(action.params.verdict)] : undefined;
  return { title: `${verdict ?? act.label}?`, ...(act.subject ? { body: [act.subject] } : {}), yes: verdict ?? act.label };
}

/** Run an act: confirm first when it asks to, or when it is consequential. `confirmed` skips the question. */
export function trigger(state: UiState, act: Act | undefined, confirmed = false): KeyResult {
  if (!act) return { state };
  if (!confirmed) {
    const confirm = guardConfirm(act);
    if (confirm) return { state: { ...state, overlay: { kind: "confirm", title: confirm.title, body: confirm.body ?? [], yes: confirm.yes ?? act.label, act: { ...act, confirm }, ...(confirm.alt ? { alt: confirm.alt } : {}), ...(confirm.defaultNo ? { defaultNo: true } : {}) } } };
  }
  if (act.effect.type === "prompt") return { state: { ...state, overlay: { kind: "prompt", spec: act.effect.prompt, value: act.effect.prompt.value ?? "" } } };
  if (act.effect.type === "choose") return { state: { ...state, overlay: { kind: "menu", title: act.effect.title, actions: act.effect.options, index: 0 } } };
  if (act.effect.type === "answer-form") {
    const { form } = act.effect;
    const phase = form.mode === "text" ? "text" as const : "choose" as const;
    return {
      state: {
        ...state,
        overlay: {
          kind: "answer",
          title: form.title,
          mode: form.mode,
          options: form.options,
          ...(form.recommended ? { recommended: form.recommended } : {}),
          ...(form.emptyHint ? { emptyHint: form.emptyHint } : {}),
          selected: [],
          note: "",
          index: form.explicit ? -1 : 0,
          phase,
          scroll: 0,
          submit: form.submit,
        },
      },
    };
  }
  return { state, effect: act.effect, act };
}

function overlayKey(state: UiState, overlay: Overlay, key: string, ctx: KeyContext): KeyResult {
  const close = { ...state, overlay: null };
  const page = ctx.page;
  switch (overlay.kind) {
    case "help": {
      const step = key === "down" || key === "j" ? 1 : key === "up" || key === "k" ? -1 : key === "pagedown" ? page : key === "pageup" ? -page : 0;
      // The renderer clamps to the last row; the cap only stops runaway scrolling.
      if (step) return { state: { ...state, overlay: { kind: "help", scroll: Math.max(0, Math.min(200, (overlay.scroll ?? 0) + step)) } } };
      return { state: key === "?" || key === "escape" || key === "q" || key === "enter" ? close : state };
    }
    case "confirm":
      if (key === "enter" && overlay.defaultNo) return { state: close };
      if (key === "y" || key === "Y" || key === "enter") {
        const { confirm: _, ...act } = overlay.act;
        return trigger(close, act, true);
      }
      if (overlay.alt && key === overlay.alt.key) return trigger(close, overlay.alt.act, true);
      return { state: key === "n" || key === "N" || key === "escape" ? close : state };
    case "menu": {
      if (key === "escape") return { state: close };
      if (/^[1-9]$/.test(key)) return trigger(close, overlay.actions[Number(key) - 1]);
      if (key === "enter") return trigger(close, overlay.actions[overlay.index]);
      const move = key === "up" || key === "k" ? -1 : key === "down" || key === "j" ? 1 : 0;
      return { state: move ? { ...state, overlay: { ...overlay, index: Math.max(0, Math.min(overlay.actions.length - 1, overlay.index + move)) } } : state };
    }
    case "prompt": {
      if (key === "escape") return { state: close };
      if (key === "backspace") return { state: { ...state, overlay: { ...overlay, value: Array.from(overlay.value).slice(0, -1).join(""), error: undefined } } };
      if (key === "enter") {
        if (overlay.submitting) return { state };
        const value = overlay.value.trim();
        if (!value && overlay.spec.required) return { state: { ...state, overlay: { ...overlay, error: overlay.spec.required } } };
        const max = overlay.spec.maxLength;
        if (max !== undefined && value.length > max) {
          return { state: { ...state, overlay: { ...overlay, error: `Must be at most ${max} characters (${value.length}).` } } };
        }
        const effect = overlay.spec.submit(value);
        const isAnswer = effect?.type === "action" && (effect.action.op === "run.answer" || effect.action.op === "question.answer");
        // Answer prompts stay open until the controller confirms success / invalid_input.
        if (effect && isAnswer) {
          return {
            state: { ...state, overlay: { ...overlay, error: undefined, submitting: true } },
            effect,
            act: { label: overlay.spec.title, effect },
          };
        }
        return effect ? trigger(close, { label: overlay.spec.title, effect }, true) : { state: close };
      }
      if (key.length && !["up", "down", "left", "right", "tab", "backtab", "pageup", "pagedown"].includes(key) && !/[\x00-\x1f\x7f]/.test(key)) {
        const max = overlay.spec.maxLength;
        if (max !== undefined && overlay.value.length >= max) {
          return { state: { ...state, overlay: { ...overlay, error: `Must be at most ${max} characters.` } } };
        }
        return { state: { ...state, overlay: { ...overlay, value: overlay.value + key, error: undefined } } };
      }
      return { state };
    }
    case "answer":
      return answerOverlayKey(state, overlay, key, close, ctx);
  }
}

function answerOverlayKey(
  state: UiState,
  overlay: Extract<Overlay, { kind: "answer" }>,
  key: string,
  close: UiState,
  ctx: KeyContext,
): KeyResult {
  if (key === "escape") return { state: close };
  if (overlay.submitting) return { state };
  // One press moves by less than the question rows on screen, so no line is skipped:
  // the body less the box, the rows under the question and the two "more" markers.
  const page = Math.max(1, ctx.bodyHeight === undefined ? 1 : ctx.bodyHeight - 4 - (overlay.recommended ? 1 : 0)
    - answerFooterRows({ phase: overlay.phase, mode: overlay.mode, optionsLength: overlay.options.length,
      hasRecommended: !!overlay.recommended, hasError: !!overlay.error }));
  if (key === "pagedown" || key === "pageup") {
    const step = key === "pagedown" ? page : -page;
    // Cap at the wrapped question, not a fixed 500: past-end PgUp must move the view again.
    // Same wrap width as the answer box renderer (min(terminal, 72) - 4).
    const questionRows = wrap(overlay.title, answerQuestionWrapWidth(ctx.width ?? 80)).length;
    const questionRoom = Math.max(1, (ctx.bodyHeight ?? page + 4) - 4
      - (overlay.recommended ? 1 : 0)
      - answerFooterRows({ phase: overlay.phase, mode: overlay.mode, optionsLength: overlay.options.length,
        hasRecommended: !!overlay.recommended, hasError: !!overlay.error }));
    const maxScroll = Math.max(0, questionRows - Math.max(1, questionRoom - 1));
    return {
      state: {
        ...state,
        overlay: { ...overlay, scroll: Math.max(0, Math.min(maxScroll, (overlay.scroll ?? 0) + step)) },
      },
    };
  }
  const choicesFit = ctx.bodyHeight === undefined || answerOverlayFits({
    phase: overlay.phase,
    mode: overlay.mode,
    optionsLength: overlay.options.length,
    hasRecommended: !!overlay.recommended,
    hasError: !!overlay.error,
    plain: false,
    bodyHeight: ctx.bodyHeight,
  });
  const refuseTiny = (): KeyResult => ({
    state: {
      ...state,
      overlay: { ...overlay, error: "Make the terminal taller to see the choices and answer." },
    },
  });
  /** Submit without closing: invalid_input must keep picks / typed text. */
  const finish = (answer: string, note?: string): KeyResult => {
    if (!choicesFit) return refuseTiny();
    if (answer.length > QUESTION_ANSWER_MAX) {
      return { state: { ...state, overlay: { ...overlay, error: `Answer must be at most ${QUESTION_ANSWER_MAX} characters (${answer.length}).` } } };
    }
    if (note !== undefined && note.length > QUESTION_NOTE_MAX) {
      return { state: { ...state, overlay: { ...overlay, error: `Note must be at most ${QUESTION_NOTE_MAX} characters (${note.length}).` } } };
    }
    const effect = overlay.submit(answer, note);
    return {
      state: { ...state, overlay: { ...overlay, error: undefined, submitting: true } },
      effect,
      act: { label: "Answer", effect },
    };
  };
  if (overlay.phase === "text" || overlay.phase === "note") {
    if (key === "backspace") {
      return { state: { ...state, overlay: { ...overlay, note: Array.from(overlay.note).slice(0, -1).join(""), error: undefined } } };
    }
    if (key === "enter") {
      if (!choicesFit) return refuseTiny();
      const note = overlay.note.trim();
      if (overlay.phase === "note" && !note) {
        return { state: { ...state, overlay: { ...overlay, error: "Add a note for the revision." } } };
      }
      if (overlay.phase === "text" && !note) {
        return { state: { ...state, overlay: { ...overlay, error: "Add an answer first." } } };
      }
      if (overlay.phase === "text") return finish(note);
      const revise = overlay.selected[0] ?? overlay.options.find(o => o.value.toLowerCase() === "revise")?.value ?? "revise";
      return finish(revise, note);
    }
    if (key.length && !["up", "down", "left", "right", "tab", "backtab", "pageup", "pagedown"].includes(key) && !/[\x00-\x1f\x7f]/.test(key)) {
      const max = overlay.phase === "note" ? QUESTION_NOTE_MAX : QUESTION_ANSWER_MAX;
      if (overlay.note.length >= max) {
        return { state: { ...state, overlay: { ...overlay, error: `${overlay.phase === "note" ? "Note" : "Answer"} must be at most ${max} characters.` } } };
      }
      return { state: { ...state, overlay: { ...overlay, note: overlay.note + key, error: undefined } } };
    }
    return { state };
  }
  if (overlay.mode === "yes_no") {
    if (key === "y" || key === "Y") return finish(overlay.options.find(o => /^yes$/i.test(o.value))?.value ?? "yes");
    if (key === "n" || key === "N") return finish(overlay.options.find(o => /^no$/i.test(o.value))?.value ?? "no");
  }
  const move = key === "up" || key === "k" ? -1 : key === "down" || key === "j" ? 1 : 0;
  if (move) {
    // In yes_no mode the form starts with nothing chosen (explicit). Map the first
    // move predictably (Down -> Yes, Up -> No) instead of clamping -1 to 0, so a
    // choice is always visible before Enter can answer. Other explicit modes keep
    // their first-option default, but never inherit a stale error.
    if (overlay.mode === "yes_no" && overlay.index < 0) {
      const next = move > 0 ? 0 : Math.max(0, overlay.options.length - 1);
      return { state: { ...state, overlay: { ...overlay, index: next, error: undefined } } };
    }
    return { state: { ...state, overlay: { ...overlay, index: Math.max(0, Math.min(overlay.options.length - 1, overlay.index + move)), error: undefined } } };
  }
  if (key === " " && overlay.mode === "multi") {
    const value = overlay.options[overlay.index]?.value;
    if (!value) return { state };
    const rejected = optionValueRejected(value);
    if (rejected) {
      return { state: { ...state, overlay: { ...overlay, error: rejected } } };
    }
    const selected = overlay.selected.includes(value)
      ? overlay.selected.filter(v => v !== value)
      : [...overlay.selected, value];
    return { state: { ...state, overlay: { ...overlay, selected, error: undefined } } };
  }
  if (key === "enter") {
    if (!choicesFit) return refuseTiny();
    const current = overlay.options[overlay.index];
    if (!current) {
      return { state: { ...state, overlay: { ...overlay, error: overlay.options.length
        ? "Choose first: move with the arrow keys, or press the option's key."
        : "No options to choose. Esc to close." } } };
    }
    if (overlay.mode === "multi") {
      if (!overlay.selected.length) {
        return { state: { ...state, overlay: { ...overlay, error: "Choose at least one option (space to toggle)." } } };
      }
      try {
        return finish(encodeMultiAnswer(overlay.options, overlay.selected));
      } catch (error) {
        return { state: { ...state, overlay: { ...overlay, error: error instanceof Error ? error.message : String(error) } } };
      }
    }
    const rejected = optionValueRejected(current.value);
    if (rejected) {
      return { state: { ...state, overlay: { ...overlay, error: rejected } } };
    }
    if (overlay.mode === "approve_revise" && current.value.toLowerCase() === "revise") {
      return { state: { ...state, overlay: { ...overlay, selected: [current.value], phase: "note", note: "", error: undefined } } };
    }
    return finish(current.value);
  }
  if (/^[1-9]$/.test(key) && overlay.mode !== "multi" && overlay.mode !== "yes_no") {
    if (!choicesFit) return refuseTiny();
    const option = overlay.options[Number(key) - 1];
    if (!option) return { state };
    const rejected = optionValueRejected(option.value);
    if (rejected) {
      return { state: { ...state, overlay: { ...overlay, error: rejected } } };
    }
    if (overlay.mode === "approve_revise" && option.value.toLowerCase() === "revise") {
      return { state: { ...state, overlay: { ...overlay, selected: [option.value], phase: "note", note: "", error: undefined } } };
    }
    return finish(option.value);
  }
  return { state };
}

/** Global and list keys. Screen keys come from the selected item's `keys`. */
export function reduceKey(state: UiState, key: string, ctx: KeyContext): KeyResult {
  if (key === "interrupt") return { state, quit: true };
  if (state.overlay) return overlayKey(state, state.overlay, key, ctx);
  const item = selectedItem(state, ctx.items, ctx.initial);
  const detail = state.focus === "detail";

  // Inside a settings section, row keys (including ← → for values) win over navigation.
  if (state.screen === "settings" && detail && item?.keys[key]) return trigger(state, item.keys[key]);
  // Settings section navigation: the list of sections is the outer level.
  if (state.screen === "settings" && ctx.sections && !detail) {
    const i = Math.max(0, ctx.sections.indexOf(state.section));
    if (key === "up" || key === "k") return { state: { ...state, section: ctx.sections[Math.max(0, i - 1)]!, scroll: 0 } };
    if (key === "down" || key === "j") return { state: { ...state, section: ctx.sections[Math.min(ctx.sections.length - 1, i + 1)]!, scroll: 0 } };
    if (key === "enter" || key === "right" || key === "l") return { state: { ...state, focus: "detail", scroll: 0 } };
  }
  if (key === "escape" || key === "left" || key === "h" && detail) {
    // Narrow run detail: Esc returns to the tree before closing the run.
    if (state.screen === "runs" && state.runView && key === "escape") {
      if (detail) return { state: { ...state, focus: "list", scroll: 0 } };
      // Restore the run list row (step:* selection would reset the list to the first row).
      return {
        state: {
          ...state,
          runView: null,
          focus: "list",
          scroll: 0,
          overlay: null,
          selected: { ...state.selected, runs: `run:${state.runView}` },
        },
      };
    }
    if (detail) return { state: { ...state, focus: "list", scroll: 0 } };
    if (key === "escape" && state.screen === "settings") return { state: go(state, "home") };
    if (key === "escape") return { state };
  }
  if (key === "q") return { state, quit: true };
  if (key === "?") return { state: { ...state, overlay: { kind: "help" } } };
  if (SCREEN_KEYS[key] && ctx.tabs.includes(SCREEN_KEYS[key]!)) return { state: go(state, SCREEN_KEYS[key]!) };
  if (key === "tab" || key === "backtab") {
    const i = ctx.tabs.indexOf(state.screen), step = key === "tab" ? 1 : -1;
    return { state: go(state, ctx.tabs[(i + step + ctx.tabs.length) % ctx.tabs.length]!) };
  }
  if (key === ",") return { state: go(state, "settings") };
  if (key === "R" || key === "\x12") return { state, refresh: true };
  if (key === "f" && state.screen !== "settings") {
    const scopes: (string | null)[] = [null, ...ctx.repos], i = scopes.indexOf(state.scope);
    return { state: { ...state, scope: scopes[(i + 1) % scopes.length] ?? null, selected: {} } };
  }

  // Narrow detail drill-in scrolls; wide detail is always visible.
  if (detail && state.screen !== "settings") {
    if (key === "up" || key === "k") return { state: { ...state, scroll: Math.max(0, state.scroll - 1) } };
    if (key === "down" || key === "j") return { state: { ...state, scroll: state.scroll + 1 } };
  }
  const i = index(ctx.items, item?.id);
  if (key === "up" || key === "k") return { state: select(state, ctx.items, i - 1) };
  if (key === "down" || key === "j") return { state: select(state, ctx.items, i + 1) };
  if (key === "pageup") return { state: select(state, ctx.items, i - Math.max(1, ctx.page)) };
  if (key === "pagedown") return { state: select(state, ctx.items, i + Math.max(1, ctx.page)) };
  if (key === "home") return { state: select(state, ctx.items, 0) };
  if (key === "end") return { state: select(state, ctx.items, ctx.items.length - 1) };
  if ((key === "right" || key === "l") && ctx.hasDetail && !ctx.wide && item) return { state: { ...state, focus: "detail", scroll: 0 } };
  if (key === ".") {
    const actions = item ? [...(item.primary ? [item.primary] : []), ...item.actions] : [];
    return actions.length ? { state: { ...state, overlay: { kind: "menu", title: "Actions", actions, index: 0 } } } : { state };
  }
  if (key === "enter") {
    if (ctx.hasDetail && !ctx.wide && !detail && item && !item.primary) return { state: { ...state, focus: "detail", scroll: 0 } };
    return trigger(state, item?.primary);
  }
  if (item?.keys[key]) return trigger(state, item.keys[key]);
  return { state };
}
