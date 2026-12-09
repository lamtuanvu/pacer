import { expect, test } from "bun:test";
import { renderToString } from "preact-render-to-string";
import { TaskContext } from "../app/src/screens/task-shared";
import { initialState } from "../app/src/data/store";
import { emptySnapshot } from "../src/link/envelope";
import { AppUpdateSection, followSettingsAppUpdate } from "../app/src/screens/settings/AppUpdate";
import { AppUpdateNotice } from "../app/src/shell/UpdateNotice";
import { SettingsGeneral } from "../app/src/screens/settings/General";
import { settingsAttention } from "../app/src/settings-pages";
import { desktopUpdateIndicator } from "../src/view-model/updates";
import { adoptionStatus, desktopStatus } from "./fixtures/desktop-update/status";
import { readAppUpdate, runAppUpdate, configureAppUpdate, watchAppUpdate } from "../app/src/platform/native";
import type { AppUpdateState } from "../src/view-model/app-update";

const api = { call: async <T,>() => ({} as T), hello: async () => ({ protocol: "3.0.0", pacer: "1.0.0", ops: [], events: [] }), snapshot: async () => ({ protocol: "3.0.0", seq: 0, snapshot: emptySnapshot() }) };
const base: AppUpdateState = { phase: "upToDate", current: "1.0.0", version: null, notes: null, received: 0, total: null, failure: null, checkedAt: 1_800_000_000_000, channel: "stable", auto: true, downloadPage: "https://example.test/releases/latest" };
const config = (channel: string) => ({ keys: { update_channel: { value: channel, source: "strategy.yaml" } } }) as never;
const render = (update: AppUpdateState, serviceVersion: string | null = "1.0.0", extra: Partial<Parameters<typeof AppUpdateSection>[0]> = {}) => renderToString(
  <TaskContext.Provider value={{ api, state: { ...initialState(), connected: true, features: { readModel: true, ops: new Set<string>() } } } as never}>
    <AppUpdateSection update={update} serviceVersion={serviceVersion} set={() => {}} initialConfig={config("stable")} {...extra}/>
  </TaskContext.Provider>);

test("the channel shown is pacer's update_channel setting, not the last check's", () => {
  const html = render({ ...base, channel: "stable" }, "1.0.0", { initialConfig: config("nightly") });
  expect(html).toContain("Update channel");
  expect(html).toContain("Nightly builds are untested daily snapshots of main.");
  expect(render({ ...base, channel: "nightly" })).not.toContain("Nightly builds are untested");
});

test("the service replacement offer stays reachable, without the old updater's diagnostics", () => {
  const offered = render(base, "1.0.0", { initialConnection: { state: "unavailable", reason: "service-takeover" } });
  expect(offered).toContain("The pacer service runs another copy of pacer, not this app's.");
  expect(offered).toContain("Use the app's service");
  expect(offered).not.toContain("Automatic desktop updates are unavailable");
  expect(offered).not.toContain("Automatic updates are paused");
  for (const reason of ["service-identity", "handshake", "connection"] as const) {
    const html = render(base, "1.0.0", { initialConnection: { state: "unavailable", reason } });
    expect(html).not.toContain("Use the app's service");
    expect(html).not.toContain("Automatic desktop updates are unavailable");
    expect(html).not.toContain("desktop update");
  }
});

test("an available update shows one install button and the release notes", () => {
  const html = render({ ...base, phase: "available", version: "1.1.0", notes: "Faster starts." });
  expect(html).toContain("pacer · 1.0.0 → 1.1.0");
  expect(html).toContain("Install 1.1.0");
  expect(html).toContain("What's new in 1.1.0");
  expect(html).not.toContain("Download the latest version");
  expect(html).not.toContain("Try again");
});

test("the notice uses the same words as Settings for an available update", () => {
  const html = renderToString(<AppUpdateNotice update={{ ...base, phase: "available", version: "1.1.0" }} hidden={false} set={() => {}}/>);
  expect(html).toContain("Update available · 1.1.0");
  expect(html).toContain("Install 1.1.0");
  expect(html).not.toContain("Update ready");
  expect(html).not.toContain("Restart to update");
});

test("a locked channel says why, and only the buttons are marked busy", () => {
  const checking = render({ ...base, phase: "checking" });
  expect(checking).toContain("You can change the channel after this check finishes.");
  const downloading = render({ ...base, phase: "downloading", version: "1.1.0" });
  expect(downloading).toContain("You can change the channel after this update finishes.");
  expect(downloading.match(/<div[^>]*aria-busy[^>]*>/)![0]).toContain("u3-actions");
  // The card that holds the polite status is never busy, so the phase is announced.
  expect(downloading.match(/<div[^>]*u3-desktop-update[^>]*>/)![0]).not.toContain("aria-busy");
  expect(downloading).toMatch(/<div[^>]*role="status"[^>]*>Downloading update</);
  expect(render(base)).not.toContain("You can change the channel");
});

test("a failed update always shows the way out, and a read-only folder offers only the download", () => {
  const network = render({ ...base, phase: "failed", version: "1.1.0", failure: { kind: "network", message: "tcp reset" } });
  expect(network).toContain("Try again");
  expect(network).toContain("Download the latest version");
  expect(network).not.toContain("tcp reset");
  const denied = render({ ...base, phase: "failed", version: "1.1.0", failure: { kind: "permission", message: "EACCES" } });
  expect(denied).not.toContain("Try again");
  expect(denied).toContain("Download the latest version");
});

test("the service line says when the service will follow the app", () => {
  expect(render(base)).toContain("Service 1.0.0");
  expect(render(base)).not.toContain("updates to match");
  expect(render(base, "0.9.0")).toContain("Service 0.9.0 · updates to match the app when the app restarts");
  // While moving the service to the app is failing, the version line says so instead of promising a restart.
  const failing = render(base, "0.9.0", { initialConnection: { state: "unsupported", reason: null, serviceMove: { title: "pacer couldn't move the service to this app's copy", reason: "r", detail: "d", reinstall: false } } });
  expect(failing).toContain("Service 0.9.0 · moving it to this app's copy failed; see below");
  expect(failing).not.toContain("when the app restarts");
});

test("a build that cannot update hides the settings it cannot honor", () => {
  const html = render({ ...base, phase: "unsupported" });
  expect(html).toContain("Download the latest version");
  expect(html).not.toContain("Install updates automatically");
  expect(html).not.toContain("Update channel");
  expect(render(base)).toContain("Install updates automatically");
});

test("the platform functions call the shell's commands and tolerate a shell without them", async () => {
  const calls: [string, unknown][] = [];
  const reply = { ...base, phase: "checking" };
  const host = { __TAURI__: {
    core: { invoke: async (command: string, args?: unknown) => { calls.push([command, args]); return command === "app_update_download_page" ? null : reply; } },
    event: { listen: async (name: string, callback: (event: { payload: unknown }) => void) => { calls.push(["listen", name]); callback({ payload: reply }); callback({ payload: { phase: "nonsense" } }); return () => { calls.push(["unlisten", name]); }; } },
  } };
  expect((await readAppUpdate(host as never))?.phase).toBe("checking");
  expect((await runAppUpdate("install", host as never))?.phase).toBe("checking");
  expect(await runAppUpdate("download_page", host as never)).toBeNull();
  await configureAppUpdate({ auto: false }, host as never);
  const seen: string[] = [];
  (await watchAppUpdate(state => seen.push(state.phase), host as never))();
  expect(seen).toEqual(["checking"]);
  expect(calls).toEqual([["app_update_state", undefined], ["app_update_install", undefined], ["app_update_download_page", undefined], ["app_update_configure", { auto: false }], ["listen", "app-update"], ["unlisten", "app-update"]]);
  expect(await readAppUpdate({} as never)).toBeNull();
  expect(await readAppUpdate({ __TAURI__: { core: { invoke: async () => { throw Error("unknown command"); } } } } as never)).toBeNull();
  await expect(runAppUpdate("check", {} as never)).rejects.toThrow("App updates unavailable");
});

test("Settings never lets the first read's slower answer replace a newer announced state", async () => {
  const seen: (AppUpdateState | null)[] = [];
  let announce!: (state: AppUpdateState) => void, answer!: (state: AppUpdateState | null) => void, unlistened = 0;
  const stop = followSettingsAppUpdate(state => seen.push(state),
    () => new Promise(resolve => { answer = resolve; }),
    async change => { announce = change; return () => { unlistened++; }; });
  // The read was issued while checking; the check finished before the read answered.
  const upToDate = { ...base, phase: "upToDate" as const };
  announce(upToDate);
  answer({ ...base, phase: "checking" });
  await Bun.sleep(0);
  expect(seen).toEqual([upToDate]);
  stop();
  expect(unlistened).toBe(1);
  // A shell without the updater still answers once, with null.
  const none: (AppUpdateState | null)[] = [];
  followSettingsAppUpdate(state => none.push(state), async () => null, async () => { throw Error("not allowed"); });
  await Bun.sleep(0);
  expect(none).toEqual([null]);
});

// The bridge service reports an app older than itself as an error meant for 0.22.x apps (ADR 0034).
const olderApp = [desktopStatus({ phase: "error", actions: [], error: { code: "app_older_than_service", message: "This pacer app is older than its service and can't update itself.", hint: "Get the latest pacer app" } })];

test("Settings attention follows the app's own updater, and an older shell keeps the service's", () => {
  const snapshot = { ...emptySnapshot(), desktopUpdates: olderApp };
  const service = desktopUpdateIndicator(olderApp)!;
  expect(service.tone).toBe("bad");
  // An older shell (no updater of its own): the service's status, as before.
  expect(settingsAttention(snapshot, null)).toMatchObject({ app: { label: service.label, tone: "bad" } });
  expect(settingsAttention(snapshot, null, null).app?.label).toBe(service.label);
  // A self-updating app: the service's guidance for older apps is noise.
  expect(settingsAttention(snapshot, null, base).app).toBeUndefined();
  expect(settingsAttention(snapshot, null, "loading").app).toBeUndefined();
  expect(settingsAttention(snapshot, null, { ...base, phase: "available", version: "1.1.0" }).app).toMatchObject({ label: "Update available", tone: "info" });
  // A service adoption that needs attention still comes from the service.
  const adopting = [desktopStatus({ adoption: adoptionStatus({ phase: "recovery-failed" }) })];
  expect(settingsAttention({ ...emptySnapshot(), desktopUpdates: adopting }, null, base).app?.label).toBe("Service recovery needs attention");
});

test("the Settings overview reads the app's update from the app on a new shell and from the service on an older one", () => {
  const state = { ...initialState(), connected: true, snapshot: { ...emptySnapshot(), desktopUpdates: olderApp }, features: { readModel: true, ops: new Set<string>() } };
  const overview = (appUpdate?: AppUpdateState | null) => renderToString(
    <TaskContext.Provider value={{ api, state } as never}><SettingsGeneral initialData={{ appUpdate }}/></TaskContext.Provider>);
  const service = desktopUpdateIndicator(olderApp)!.label;
  expect(overview(undefined)).toContain(service);
  expect(overview(null)).toContain(service);
  expect(overview(base)).not.toContain(service);
  expect(overview({ ...base, phase: "available", version: "1.1.0" })).toContain("Update available");
});

test("the tray shows the app's update with no service snapshot", async () => {
  const { Tray } = await import("../app/src/tray/Tray");
  const { createTrayIpc } = await import("../app/src/tray/ipc");
  const ipc = createTrayIpc({ location: { assign() {} } });
  const tray = (appUpdate: AppUpdateState | null) => renderToString(<Tray api={api as never} ipc={ipc} snapshot={null} appUpdate={appUpdate}/>);
  const offline = tray({ ...base, phase: "available", version: "1.1.0" });
  expect(offline).toContain("Update available");
  expect(tray({ ...base, phase: "failed", version: "1.1.0", failure: { kind: "network", message: "x" } })).toContain("Update didn't finish");
  expect(tray(base)).not.toContain("Update available");
  expect(tray(null)).not.toContain("Update");
});
