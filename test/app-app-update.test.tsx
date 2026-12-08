import { expect, test } from "bun:test";
import { renderToString } from "preact-render-to-string";
import { TaskContext } from "../app/src/screens/task-shared";
import { initialState } from "../app/src/data/store";
import { emptySnapshot } from "../src/link/envelope";
import { AppUpdateSection } from "../app/src/screens/settings/AppUpdate";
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
  expect(offered).toContain("The pacer service was replaced by another build.");
  expect(offered).toContain("Review service replacement");
  expect(offered).not.toContain("Automatic desktop updates are unavailable");
  expect(offered).not.toContain("Automatic updates are paused");
  for (const reason of ["service-identity", "handshake", "connection"] as const) {
    const html = render(base, "1.0.0", { initialConnection: { state: "unavailable", reason } });
    expect(html).not.toContain("Review service replacement");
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
