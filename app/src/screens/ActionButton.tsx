import { useTaskContext } from './task-shared';
import { useEffect, useRef, useState } from "preact/hooks";
import type { Action } from "../../../src/api/read-model/types";
import type { ActionRunner } from "../data/actions";
import type { StoreState } from "../data/store";
import { useDialogs } from "../ds/useDialogs";
import { Button } from "../ds/Button";
import { afterAction, afterVerdict } from "../data/announce";
import { verdictAnnouncement } from "../../../src/view-model/run-gate";

/** One button for one service action, with its own pending, error and already-handled state. */
export function ActionButton({ runner, id, item, action, confirmDone, strong = false, "aria-label": ariaLabel }: { runner: ActionRunner; id: string;
  /** The attention item offering the action; `id` then starts with `<item>:`, so its choices settle together. */
  item?: string; action: Action; confirmDone?: (s: StoreState) => boolean; strong?: boolean; "aria-label"?: string }) {
  useTaskContext();
  const unavailable = runner.unavailable(action);
  const dialogs = useDialogs();
  const [state, setState] = useState(runner.state(id));
  const settlingNow = () => !!item && runner.settling(item);
  const [settling, setSettling] = useState(settlingNow);
  useEffect(() => runner.subscribe(() => { setState(runner.state(id)); setSettling(settlingNow()); }), [runner, id, item]);
  // A busy button is disabled and loses focus: it takes it back once the call ends.
  const button = useRef<HTMLButtonElement>(null), pressed = useRef(false), inFlight = useRef(false);
  useEffect(() => {
    if (state.status === "pending" || settling || !pressed.current) return;
    pressed.current = false;
    const active = button.current?.ownerDocument.activeElement;
    if (!active || active === button.current?.ownerDocument.body) button.current?.focus();
  }, [state.status, settling]);
  const click = async () => {
    if (inFlight.current || state.status === "pending") return;
    const ask = runner.needsConfirm(action);
    if (ask && !await dialogs.confirm(ask, action.label, action.label)) return;
    pressed.current = true;
    inFlight.current = true;
    try {
      // Read before the call: the row can leave the page while it runs.
      const control = button.current;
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
    <Button ref={button} disabled={!!unavailable || settling} title={unavailable} aria-label={ariaLabel} size="sm" variant={action.style === "danger" ? "danger" : strong ? "primary" : "secondary"} busy={state.status === "pending"} onClick={click}>{state.status === "pending" ? `${action.label}…` : action.label}</Button>
    {unavailable && <span className="muted">{unavailable}</span>}
    {dialogs.dialog}
    {state.status === "error" && <span className="op-error" role="status">{state.message}{state.hint ? ` · ${state.hint}` : ""}</span>}
    {state.status === "handled" && <span className="muted" role="status">{state.message}</span>}
    {state.status === "done" && <span className={settling ? "muted" : "sr-only"} role="status">Done</span>}
  </span>;
}
