import { useEffect, useState } from "preact/hooks";
import { readDesktopUpdateConnection, type DesktopUpdateConnection as Connection } from "../../data/desktop";
import { desktopConnectionView } from "../../../../src/view-model/updates";
import { openDesktopTakeover, retryServiceMove } from "../../data/desktop";
import { Button } from "../../ds/Button";
import { Stack } from "../../ds/Page";
import { ErrorMessage } from "../task-shared";

/** Opens the desktop's confirmation page; a failure becomes plain copy for the user. */
export async function reviewServiceReplacement(open: () => Promise<void>, failure: string): Promise<Error | null> {
  try { await open(); return null; }
  catch { return new Error(failure); }
}

/** The shell's connection to the service, read every 5 seconds while the window is visible. */
export function useDesktopUpdateConnection(enabled: boolean, initial: Connection | null = { state: "connecting", reason: null }): Connection | null {
  const [connection, setConnection] = useState<Connection | null>(initial);
  useEffect(() => {
    if (!enabled) return;
    let active = true, reading = false;
    const refresh = async () => {
      if (!active || (typeof document !== "undefined" && document.visibilityState !== "visible")) return;
      if (reading) return;
      reading = true;
      try { const value = await readDesktopUpdateConnection(); if (active) setConnection(value); }
      catch { if (active) setConnection(null); }
      finally { reading = false; }
    };
    void refresh();
    const timer = setInterval(() => void refresh(), 5000);
    const onVisibility = () => { if (document.visibilityState === "visible") void refresh(); };
    if (typeof document !== "undefined") document.addEventListener("visibilitychange", onVisibility);
    return () => { active = false; clearInterval(timer); if (typeof document !== "undefined") document.removeEventListener("visibilitychange", onVisibility); };
  }, [enabled]);
  return connection;
}

function TakeoverButton({ view, open }: { view: ReturnType<typeof desktopConnectionView>; open: () => Promise<void> }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error | null>(null);
  const review = async () => {
    setBusy(true);
    setError(null);
    setError(await reviewServiceReplacement(open, view.takeoverError));
    setBusy(false);
  };
  return <>
    {view.takeoverAction && <div><Button busy={busy} onClick={() => void review()}>{view.takeoverAction}</Button></div>}
    <ErrorMessage error={error}/>
  </>;
}

export function DesktopUpdateConnection({ connection, open = openDesktopTakeover }: { connection: Connection | null; open?: () => Promise<void> }) {
  const view = desktopConnectionView(connection);
  return <Stack space="compact">
    <div role="status" aria-live="polite"><strong>{view.label}</strong><p>{view.detail}</p>{view.terminalNote && <p>{view.terminalNote}</p>}</div>
    <TakeoverButton view={view} open={open}/>
  </Stack>;
}

/** "In 5 min" / "in 20 s" for the next automatic try. */
export function serviceMoveWait(seconds: number): string {
  return seconds >= 60 ? `in ${Math.ceil(seconds / 60)} min` : seconds > 0 ? `in ${seconds} s` : "shortly";
}

/**
 * A failed move of the service to this app's copy. The app keeps using the current service;
 * this says why, when it tries again, and offers Try again (ADR 0034 service sync).
 */
export function ServiceMoveNotice({ connection, retry = retryServiceMove }: { connection: Connection | null; retry?: () => Promise<void> }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error | null>(null);
  const move = connection?.serviceMove;
  if (!move) return null;
  const again = async () => {
    setBusy(true);
    setError(null);
    try { await retry(); }
    catch { setError(new Error("pacer couldn't start another try. Quit and reopen pacer to try again.")); }
    setBusy(false);
  };
  return <Stack space="compact">
    <div role="status">
      <strong>pacer couldn't move the service to this app's copy</strong>
      <p>{move.error}. pacer keeps using the current service and tries again {serviceMoveWait(move.retryIn)}.</p>
    </div>
    <div><Button busy={busy} onClick={() => void again()}>Try again</Button></div>
    <ErrorMessage error={error}/>
  </Stack>;
}

/** Only the service-replacement offer. The rest of the view describes the old updater's handshake. */
export function ServiceTakeoverOffer({ connection, open = openDesktopTakeover }: { connection: Connection | null; open?: () => Promise<void> }) {
  const view = desktopConnectionView(connection);
  if (!view.takeoverAction) return null;
  return <Stack space="compact">
    <p role="status">The pacer service runs another copy of pacer, not this app's.</p>
    <TakeoverButton view={view} open={open}/>
  </Stack>;
}
