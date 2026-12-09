import { useMemo, useRef, useState } from "preact/hooks";
import { updateIntent, updateNotice, updateNoticeKey } from "../../../src/view-model/updates";
import { useActions } from "../data/action-context";
import { UpdateNoticeCard } from "../ds/UpdateNoticeCard";
import { useDialogs } from "../ds/useDialogs";
import { ErrorMessage, useTaskContext } from "../screens/task-shared";
import { useAppUpdate } from "../screens/settings/AppUpdate";
import { runAppUpdate } from "../data/desktop";
import { appUpdateView, type AppUpdateState } from "../../../src/view-model/app-update";
import { platform } from "../platform";

/** The app's own updater (ADR 0034): one click installs, and it is never refused. */
export function AppUpdateNotice({ update, hidden, set }: { update: AppUpdateState & { version: string }; hidden: boolean; set(next: AppUpdateState | null): void }) {
  const [dismissed, setDismissed] = useState<string | null>(null), [busy, setBusy] = useState(false), [error, setError] = useState<unknown>();
  const { version } = update;
  if (hidden || dismissed === version) return null;
  // The same state and action words as Settings and the tray (UI-10).
  const view = appUpdateView(update);
  const restoreFocus = () => document.getElementById("main-content")?.focus();
  return <UpdateNoticeCard key={version} version={version} busy={busy} title={view.label} action={view.primary!} detail="Installing restarts the app. Running tasks pause and resume after the update." restart={() => {
    setBusy(true); setError(undefined);
    void runAppUpdate("install").then(set, setError).finally(() => setBusy(false));
  }} later={() => { setDismissed(version); setError(undefined); restoreFocus(); }}><ErrorMessage error={error}/></UpdateNoticeCard>;
}

/** Session-local dismissal survives navigation; no background action grants restart permission. */
export function UpdateNotice({ hidden = false }: { hidden?: boolean }) {
  const app = useAppUpdate();
  if (platform.desktop && !app.loaded) return null;
  // A shell with its own updater owns the notice; the service-driven one below is for older shells.
  if (app.state) return app.state.phase === "available" && app.state.version ? <AppUpdateNotice update={{ ...app.state, version: app.state.version }} hidden={hidden} set={app.set}/> : null;
  return <ServiceUpdateNotice hidden={hidden}/>;
}
function ServiceUpdateNotice({ hidden }: { hidden: boolean }) {
  const { state } = useTaskContext(), runner = useActions(), dialogs = useDialogs();
  const [dismissed, setDismissed] = useState<Set<string>>(() => new Set());
  const [busy, setBusy] = useState(false), [error, setError] = useState<unknown>();
  const pending = useRef(false), intent = useMemo(() => updateIntent(), []);
  const status = updateNotice(state.snapshot?.desktopUpdates, dismissed, state.snapshot?.service?.version);
  const current = useRef(status); current.current = status;
  const eligible = !hidden && !state.sessionEnded && state.connected && state.features.ops.has("desktop.update.restart");
  const allowed = useRef(eligible); allowed.current = eligible;
  function restoreFocus() { document.getElementById("main-content")?.focus(); }
  async function restart() {
    if (!status || pending.current || !state.connected) return;
    pending.current = true;
    try {
      if (!await dialogs.confirm(`Restart pacer to install ${status.target}? Work that can keep running does; other tasks pause after about 2 minutes and resume after the update.`, "Restart to update", "Restart to update")) return;
      // A confirmation can stay open while another client changes the update.
      if (!allowed.current || current.current?.target !== status.target || current.current?.installationId !== status.installationId || current.current?.revision !== status.revision) return;
      setBusy(true); setError(undefined);
      const result = await runner.run(`desktop:${status.installationId}`, intent(status, "restart"));
      if (result.status === "error") setError(new Error(`${result.message}${result.hint ? ` · ${result.hint}` : ""}`));
      else if (result.status === "done") { setDismissed(previous => new Set([...previous, updateNoticeKey(status)])); restoreFocus(); }
    } catch (error) { setError(error); }
    finally { pending.current = false; setBusy(false); }
  }
  const visible = eligible && status;
  return <>{visible && <UpdateNoticeCard key={updateNoticeKey(status)} version={status.target!} busy={busy} restart={() => void restart()} later={() => {
    setDismissed(previous => new Set([...previous, updateNoticeKey(status)])); setError(undefined); restoreFocus();
  }}><ErrorMessage error={error}/></UpdateNoticeCard>}{dialogs.dialog}</>;
}
