import { useTaskContext } from './task-shared';
import { useEffect, useRef, useState } from "preact/hooks";
import type { Action } from "../../../src/api/read-model/types";
import type { AttentionItem } from "../../../src/attention/types";
import type { ActionRunner } from "../data/actions";
import type { StoreState } from "../data/store";
import { useDialogs } from "../ds/useDialogs";
import { Button } from "../ds/Button";
import { afterAction, afterVerdict, keepFocus } from "../data/announce";
import { verdictAnnouncement } from "../../../src/view-model/run-gate";

/** One button for one service action, with its own pending, error and already-handled state. While it waits it is
 *  marked disabled rather than disabled: a disabled control would drop focus to the page body. */
export function ActionButton({ runner, id, item, action, confirmDone, strong = false, "aria-label": ariaLabel }: { runner: ActionRunner; id: string;
  /** The attention item offering the action; `id` then starts with `<item id>:`, so its choices settle together. */
  item?: AttentionItem; action: Action; confirmDone?: (s: StoreState) => boolean; strong?: boolean; "aria-label"?: string }) {
  useTaskContext();
  const unavailable = runner.unavailable(action);
  const dialogs = useDialogs();
  const [state, setState] = useState(runner.state(id));
  const settlingNow = () => !!item && runner.settling(item.id);
  const [settling, setSettling] = useState(settlingNow);
  useEffect(() => runner.subscribe(() => { setState(runner.state(id)); setSettling(settlingNow()); }), [runner, id, item?.id]);
  const button = useRef<HTMLButtonElement>(null), acted = useRef<HTMLButtonElement | null>(null), inFlight = useRef(false);
  // The row leaves with this button: focus lost with it goes to the page at once.
  useEffect(() => () => {
    const control = acted.current;
    if (control) queueMicrotask(() => { if (!control.isConnected) keepFocus(control.ownerDocument); });
  }, []);
  useEffect(() => { if (state.status === "unconfirmed") afterAction(action, { message: state.message }); }, [state.status]);
  const waiting = state.status === "pending" || settling;
  const click = async () => {
    if (inFlight.current || state.status === "pending" || settlingNow()) return;
    const ask = runner.needsConfirm(action);
    if (ask && !await dialogs.confirm(ask, action.label, action.label)) return;
    inFlight.current = true;
    try {
      // Read before the call: the row can leave the page while it runs.
      const control = button.current;
      acted.current = control;
      const outcome = await runner.run(id, action, confirmDone, item);
      if (outcome.status === "done") {
        if (verdictAnnouncement(action)) afterVerdict(action);
        else afterAction(action, { control });
      } else if (outcome.status === "handled") {
        afterAction(action, { message: outcome.message, control });
      }
    } finally {
      inFlight.current = false;
    }
  };
  return <span className="pc-action">
    <Button ref={button} disabled={!!unavailable} aria-disabled={waiting || undefined} aria-busy={state.status === "pending" || undefined} title={unavailable} aria-label={ariaLabel} size="sm" variant={action.style === "danger" ? "danger" : strong ? "primary" : "secondary"} onClick={click}>{state.status === "pending" ? `${action.label}…` : action.label}</Button>
    {unavailable && <span className="muted">{unavailable}</span>}
    {dialogs.dialog}
    {state.status === "error" && <span className="op-error" role="status">{state.message}{state.hint ? ` · ${state.hint}` : ""}</span>}
    {(state.status === "handled" || state.status === "unconfirmed") && <span className="muted" role="status">{state.message}</span>}
    {state.status === "done" && <span className={settling ? "muted" : "sr-only"} role="status">Done</span>}
  </span>;
}
