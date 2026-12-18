import { expect, test } from "bun:test";
import { parseAppUpdate, type AppUpdateState } from "../src/view-model/app-update";
import { trayUpdate, type TrayAppUpdate } from "../app/src/tray/model";
import { followAppUpdate } from "../app/src/tray/app-update";

const app = (patch: Record<string, unknown> = {}): AppUpdateState =>
  parseAppUpdate({ phase: "upToDate", current: "1.0.0", downloadPage: "https://example.invalid/releases", ...patch })!;
// A service from before ADR 0034 may still report an old update.
const service = [{ installationId: "desktop", phase: "recovery-failed", target: "1.1.0", revision: 1, actions: [], blockers: [] }] as never;

test("the app's updater replaces the service's status in the tray", () => {
  expect(trayUpdate(service, app({ phase: "available", version: "1.1.0" }))).toEqual({ label: "Update available", tone: "info", glyph: "↓", route: "/settings/updates" });
  expect(trayUpdate(service, app({ phase: "failed", version: "1.1.0" }))).toEqual({ label: "Update didn't finish", tone: "bad", glyph: "!", route: "/settings/updates" });
  // A failed check with nothing on offer, a quiet state and an unsupported build ask for nothing.
  for (const phase of ["failed", "idle", "checking", "upToDate", "downloading", "installing", "unsupported"]) expect(trayUpdate(service, app({ phase }))).toBeNull();
});

test("a service adoption that needs attention stays in the tray", () => {
  const adopting = (phase: string) => [{ installationId: "desktop", phase: "recovery-failed", target: "9.9.9", revision: 1, actions: [], blockers: [], ownership: "attached", checkedAt: 1, error: null, adoption: { phase, blockers: [], error: null } }] as never;
  const available = app({ phase: "available", version: "1.1.0" }), failed = app({ phase: "failed", version: "1.1.0" });
  for (const phase of ["waiting", "reserved", "installing", "verifying", "restored"]) {
    const row = trayUpdate(adopting(phase), app())!;
    expect(row.label).toMatch(/service/i);
    expect(trayUpdate(adopting(phase), available)).toEqual(row);
    expect(trayUpdate(adopting(phase), "loading")).toEqual(row);
    expect(trayUpdate(adopting(phase), failed)?.label).toBe("Update didn't finish");
  }
  for (const state of [app(), available, failed]) expect(trayUpdate(adopting("recovery-failed"), state)?.label).toBe("Service recovery needs attention");
  // A settled adoption says nothing, whatever the service's update fields claim.
  for (const phase of ["available", "cancelled", "committed"]) {
    expect(trayUpdate(adopting(phase), app())).toBeNull();
    expect(trayUpdate(adopting(phase), available)?.label).toBe("Update available");
  }
});

test("an older shell keeps the service's indicator, and an unanswered shell claims nothing", () => {
  expect(trayUpdate(service, null)?.route).toBe("/settings/updates");
  expect(trayUpdate(service, null)?.tone).toBe("bad");
  expect(trayUpdate(service)).toEqual(trayUpdate(service, null));
  expect(trayUpdate(service, "loading")).toBeNull();
});

test("an announced state is not overwritten by a slower first read, and stopping unsubscribes", async () => {
  const seen: TrayAppUpdate[] = [];
  let announce!: (state: AppUpdateState) => void, answer!: (state: AppUpdateState | null) => void, unlistened = 0;
  const stop = followAppUpdate(state => seen.push(state),
    () => new Promise(resolve => { answer = resolve; }),
    async change => { announce = change; return () => { unlistened++; }; });
  const found = app({ phase: "available", version: "1.1.0" });
  announce(found); answer(app());
  await Bun.sleep(0);
  expect(seen).toEqual([found]);
  stop();
  announce(app());
  expect(seen).toEqual([found]);
  expect(unlistened).toBe(1);
});

test("a shell without the updater answers null, even when listening is refused", async () => {
  const seen: TrayAppUpdate[] = [];
  followAppUpdate(state => seen.push(state), async () => null, async () => { throw Error("not allowed"); });
  await Bun.sleep(0);
  expect(seen).toEqual([null]);
});
