import { useEffect, useRef, useState } from "preact/hooks";
import { appUpdateView, type AppUpdateState } from "../../../../src/view-model/app-update";
import { channelCatchUpNote, NIGHTLY_CHANNEL_WARNING } from "../../../../src/view-model/updates";
import { configureAppUpdate, readAppUpdate, runAppUpdate, watchAppUpdate, type AppUpdateCommand } from "../../data/desktop";
import { Button, TextAction } from "../../ds/Button";
import { Disclosure, Switch } from "../../ds/Controls";
import { SegmentedControl } from "../../ds/Patterns";
import { SettingRow } from "../../ds/SettingRow";
import { StatusPill } from "../../ds/StatusPill";
import { ErrorMessage, useTaskContext } from "../task-shared";
import { time, useResource } from "./shared";
import type { ServiceWork } from "./RunningWork";

/** The shell's update state, kept current by its `app-update` event. Null until read, or when the shell has no updater. */
export function useAppUpdate(): { state: AppUpdateState | null; loaded: boolean; set(next: AppUpdateState | null): void } {
  const [value, setValue] = useState<{ state: AppUpdateState | null; loaded: boolean }>({ state: null, loaded: false });
  useEffect(() => {
    let active = true, stop: (() => void) | undefined;
    void readAppUpdate().then(state => { if (active) setValue({ state, loaded: true }); });
    void watchAppUpdate(state => { if (active) setValue({ state, loaded: true }); }).then(unlisten => { if (active) stop = unlisten; else unlisten(); });
    return () => { active = false; stop?.(); };
  }, []);
  return { ...value, set: next => { if (next) setValue({ state: next, loaded: true }); } };
}

function RunningCount({ children }: { children: (running: number) => preact.ComponentChildren }) {
  const query = useResource<ServiceWork>("service.work", {});
  return <>{children(query.data ? query.data.counts.tasks + query.data.counts.sessions : 0)}</>;
}

/** Settings > Updates on the desktop: the app updates itself and the service follows it. */
export function AppUpdateSection({ update, serviceVersion, set }: { update: AppUpdateState; serviceVersion?: string | null; set(next: AppUpdateState | null): void }) {
  const { state } = useTaskContext();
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
    return <div className="u3-desktop-update" role="group" aria-label={`pacer ${update.current}`} aria-busy={view.busy || sending} ref={group} tabIndex={-1}>
      <div className="u3-row"><strong>pacer · {update.current}{target}</strong><StatusPill status={view}/></div>
      <div role="status" aria-live="polite"><span className="sr-only">{view.label}</span></div>
      <p>{view.detail}</p>
      {update.checkedAt !== null && <p className="u3-muted">{`Last checked ${time(update.checkedAt / 1000)}`}</p>}
      {update.notes && update.version && <Disclosure summary={`What's new in ${update.version}`}><p className="u3-release-notes">{update.notes}</p></Disclosure>}
      <div className="u3-actions">
        {view.action && <Button key={view.action} variant="primary" aria-disabled={sending} onClick={() => void run(view.action!)}>{view.primary}</Button>}
        {view.download && <Button aria-disabled={sending} onClick={() => void run("download_page")}>Download the latest version</Button>}
        <TextAction size="caption" href={update.downloadPage}>Release notes</TextAction>
      </div>
      <ErrorMessage error={error}/>
    </div>;
  };
  const supported = update.phase !== "unsupported";
  const note = channelCatchUpNote(update.current, update.channel);
  return <section id="updates" className="pc-preferences-section" aria-labelledby="updates-h">
    <h2 id="updates-h" className="pc-settings-board__label">Updates</h2>
    {state.features.ops.has("service.work") ? <RunningCount>{card}</RunningCount> : card(0)}
    {serviceVersion && <p className="u3-muted">{serviceVersion === update.current ? `Service ${serviceVersion}` : `Service ${serviceVersion} · updates to match the app when the app restarts`}</p>}
    {supported && <>
      <SettingRow variant="board" label="Install updates automatically" description="When the window isn't in use. Running tasks pause and resume.">
        <Switch checked={update.auto} disabled={sending} onChange={event => { const auto = event.currentTarget.checked; void send(() => configureAppUpdate({ auto })); }}/>
      </SettingRow>
      <SettingRow variant="board" label="Update channel" description={update.channel === "nightly" ? NIGHTLY_CHANNEL_WARNING : undefined}>
        <SegmentedControl variant="board" label="Update channel" value={update.channel} disabled={sending} options={[{ value: "stable", label: "Stable" }, { value: "nightly", label: "Nightly" }]} onChange={next => void send(() => configureAppUpdate({ channel: next === "nightly" ? "nightly" : "stable" }))}/>
      </SettingRow>
      {note && <p className="u3-muted">{note}</p>}
    </>}
  </section>;
}
