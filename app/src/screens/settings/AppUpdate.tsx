import { useEffect, useRef, useState } from "preact/hooks";
import { appUpdateView, type AppUpdateState, type ShellAppUpdate } from "../../../../src/view-model/app-update";

import { configureAppUpdate, readAppUpdate, runAppUpdate, watchAppUpdate, type AppUpdateCommand, type DesktopUpdateConnection } from "../../data/desktop";
import { platform } from "../../platform";
import type { ConfigData } from "../../model/strategy";
import { Button, TextAction } from "../../ds/Button";
import { Disclosure, Switch } from "../../ds/Controls";
import { SettingRow } from "../../ds/SettingRow";
import { StatusPill } from "../../ds/StatusPill";
import { ErrorMessage, useTaskContext } from "../task-shared";
import { time, useResource } from "./shared";
import type { ServiceWork } from "./RunningWork";
import { ServiceMoveNotice, ServiceTakeoverOffer, useDesktopUpdateConnection } from "./DesktopUpdateConnection";
import { UpdateChannel } from "./UpdateChannel";
import { followAppUpdate } from "../../tray/app-update";


/**
 * Follows the shell's updater for Settings. An announced state is newer than the first read's
 * answer, so a slow read never puts back a state the shell has left (as the tray does).
 */
export function followSettingsAppUpdate(change: (state: AppUpdateState | null) => void, read = readAppUpdate, watch = watchAppUpdate): () => void {
  return followAppUpdate(state => { if (state !== "loading") change(state); }, read, watch);
}

/** The shell's update state, kept current by its `app-update` event. Null until read, or when the shell has no updater. */
export function useAppUpdate(): { state: AppUpdateState | null; loaded: boolean; set(next: AppUpdateState | null): void } {
  const [value, setValue] = useState<{ state: AppUpdateState | null; loaded: boolean }>({ state: null, loaded: false });
  useEffect(() => followSettingsAppUpdate(state => setValue({ state, loaded: true })), []);
  return { ...value, set: next => { if (next) setValue({ state: next, loaded: true }); } };
}

/**
 * The shell's updater as indicators read it (`updateIndicator`): `"loading"` until a desktop shell answers,
 * `null` in a browser or a shell without its own updater. `initial` stands in until the shell answers.
 */
export function useShellAppUpdate(initial?: ShellAppUpdate): ShellAppUpdate {
  const app = useAppUpdate();
  if (app.loaded) return app.state;
  return initial !== undefined ? initial : platform.desktop ? "loading" : null;
}

function RunningCount({ children }: { children: (running: number) => preact.ComponentChildren }) {
  const query = useResource<ServiceWork>("service.work", {});
  return <>{children(query.data ? query.data.counts.tasks + query.data.counts.sessions : 0)}</>;
}

/** Settings > Updates on the desktop: the app updates itself and the service follows it. */
export function AppUpdateSection({ update, serviceVersion, set, initialConfig, initialConnection }: { update: AppUpdateState; serviceVersion?: string | null; set(next: AppUpdateState | null): void; initialConfig?: ConfigData; initialConnection?: DesktopUpdateConnection }) {
  const { state } = useTaskContext();
  const connection = useDesktopUpdateConnection(platform.desktop, initialConnection);
  const [error, setError] = useState<unknown>(), [sending, setSending] = useState(false);
  const group = useRef<HTMLDivElement>(null);
  async function send(action: () => Promise<AppUpdateState | null>) {
    if (sending) return;
    setSending(true); setError(undefined);
    try { set(await action()); }
    catch (failure) { setError(failure); }
    finally { setSending(false); queueMicrotask(() => { if (!group.current?.contains(document.activeElement)) group.current?.focus(); }); }
  }
  const run = (command: AppUpdateCommand) => send(() => runAppUpdate(command));
  const card = (running: number) => {
    const view = appUpdateView(update, running);
    const target = update.version && update.version !== update.current ? ` → ${update.version}` : "";
    return <div className="u3-desktop-update" role="group" aria-label={`pacer ${update.current}`} ref={group} tabIndex={-1}>
      <div className="u3-row"><strong>pacer · {update.current}{target}</strong><StatusPill status={view}/></div>
      {/* Out of the grid flow, and never inside a busy subtree, so each phase is announced. */}
      <div className="sr-only" role="status" aria-live="polite">{view.label}</div>
      <p>{view.detail}</p>
      {update.checkedAt !== null && <p className="u3-muted">{`Last checked ${time(update.checkedAt / 1000)}`}</p>}
      {update.notes && update.version && <Disclosure summary={`What's new in ${update.version}`}><p className="u3-release-notes">{update.notes}</p></Disclosure>}
      <div className="u3-actions" aria-busy={view.busy || sending}>
        {view.action && <Button key={view.action} variant="primary" aria-disabled={sending} onClick={() => void run(view.action!)}>{view.primary}</Button>}
        {view.download && <Button aria-disabled={sending} onClick={() => void run("download_page")}>Download the latest version</Button>}
        <TextAction size="caption" href={update.downloadPage}>Release notes</TextAction>
      </div>
      <ErrorMessage error={error}/>
    </div>;
  };
  const supported = update.phase !== "unsupported";
  const working = update.phase === "checking" || update.phase === "downloading" || update.phase === "installing";
  const channelReason = !working ? undefined : update.phase === "checking"
    ? "You can change the channel after this check finishes."
    : "You can change the channel after this update finishes.";
  // The setting is pacer's own (`update_channel`); a saved change asks for a check, without moving focus.
  const checkChannel = () => void runAppUpdate("check").then(set, setError);
  return <section id="updates" className="pc-preferences-section" aria-labelledby="updates-h">
    <h2 id="updates-h" className="pc-settings-board__label">Updates</h2>
    {state.features.ops.has("service.work") ? <RunningCount>{card}</RunningCount> : card(0)}
    {serviceVersion && <p className="u3-muted">{serviceVersion === update.current ? `Service ${serviceVersion}`
      : connection?.serviceMove ? `Service ${serviceVersion} · moving it to this app's copy failed; see below`
      : `Service ${serviceVersion} · updates to match the app when the app restarts`}</p>}
    <ServiceTakeoverOffer connection={connection}/>
    <ServiceMoveNotice connection={connection}/>
    {supported && <>
      <SettingRow variant="board" label="Install updates automatically" description="When the window isn't in use. Running tasks pause and resume.">
        <Switch checked={update.auto} disabled={sending} onChange={event => { const auto = event.currentTarget.checked; void send(() => configureAppUpdate({ auto })); }}/>
      </SettingRow>
      <UpdateChannel installed={update.current} initialData={initialConfig} disabled={sending || working} disabledReason={channelReason} onSaved={checkChannel}/>
    </>}
  </section>;
}
