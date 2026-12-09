import { expect, test } from "bun:test";
import { appUpdateAttention, appUpdateView, parseAppUpdate, type AppUpdateState } from "../src/view-model/app-update";

const base: AppUpdateState = { phase: "idle", current: "1.0.0", version: null, notes: null, received: 0, total: null, failure: null, checkedAt: null, channel: "stable", auto: true, downloadPage: "https://example.test/releases/latest" };
const at = (patch: Partial<AppUpdateState>): AppUpdateState => ({ ...base, ...patch });

test("the shell's reply is read strictly and unknown failure kinds degrade", () => {
  expect(parseAppUpdate(null)).toBeNull();
  expect(parseAppUpdate({ phase: "rolling-back", current: "1.0.0", downloadPage: "x" })).toBeNull();
  expect(parseAppUpdate({ phase: "idle", downloadPage: "x" })).toBeNull();
  const parsed = parseAppUpdate({ phase: "failed", current: "1.0.0", version: "1.1.0", notes: "", received: -1, total: "9", failure: { kind: "quantum", message: "boom" }, checkedAt: 5, channel: "nightly", auto: false, downloadPage: "p", extra: true });
  expect(parsed).toEqual({ phase: "failed", current: "1.0.0", version: "1.1.0", notes: null, received: 0, total: null, failure: { kind: "other", message: "boom" }, checkedAt: 5, channel: "nightly", auto: false, downloadPage: "p" });
});

test("an available update always has an install action and names the paused work", () => {
  const view = appUpdateView(at({ phase: "available", version: "1.1.0" }), 2);
  expect(view).toMatchObject({ label: "Update available", action: "install", primary: "Install 1.1.0", busy: false, download: false });
  expect(view.detail).toContain("2 running tasks pause and resume after the update.");
  expect(appUpdateView(at({ phase: "available", version: "1.1.0" }), 1).detail).toContain("1 running task pauses and resumes after the update.");
  expect(appUpdateView(at({ phase: "available", version: "1.1.0" })).detail).not.toContain("pause");
});

test("running steps are busy and offer no second action", () => {
  for (const phase of ["checking", "downloading", "installing"] as const) {
    expect(appUpdateView(at({ phase, version: "1.1.0" }))).toMatchObject({ busy: true, action: null, primary: null });
  }
  // A download or install that never ends must not trap the user: the download stays offered.
  for (const phase of ["downloading", "installing"] as const) expect(appUpdateView(at({ phase, version: "1.1.0" })).download).toBe(true);
  expect(appUpdateView(at({ phase: "downloading", received: 50, total: 200 })).detail).toBe("25% downloaded. You can keep working.");
  expect(appUpdateView(at({ phase: "downloading", received: 500, total: 200 })).detail).toStartWith("100%");
  expect(appUpdateView(at({ phase: "downloading", received: 50 })).detail).toBe("Downloading. You can keep working.");
});

test("every failure has a way out", () => {
  for (const kind of ["network", "signature", "other"] as const) {
    const view = appUpdateView(at({ phase: "failed", version: "1.1.0", failure: { kind, message: "x" } }));
    expect(view).toMatchObject({ tone: "bad", action: "install", primary: "Try again", download: true });
  }
  const denied = appUpdateView(at({ phase: "failed", version: "1.1.0", failure: { kind: "permission", message: "x" } }));
  expect(denied).toMatchObject({ action: null, primary: null, download: true });
  expect(denied.detail).toContain("install it by hand");
  expect(appUpdateView(at({ phase: "failed" }))).toMatchObject({ primary: "Try again", download: true });
  // Internal error text is diagnostics, never copy.
  expect(appUpdateView(at({ phase: "failed", failure: { kind: "other", message: "minisign: bad" } })).detail).not.toContain("minisign");
});

test("resting states offer a check, and a build without a key offers the download", () => {
  expect(appUpdateView(base)).toMatchObject({ label: "Not checked yet", action: "check", primary: "Check for updates" });
  expect(appUpdateView(at({ phase: "upToDate" }))).toMatchObject({ label: "Up to date", tone: "good", action: "check" });
  expect(appUpdateView(at({ phase: "unsupported" }))).toMatchObject({ action: null, download: true });
});

test("an app that runs from a place it cannot replace says to move it and offers only the download", () => {
  const translocated = parseAppUpdate({ phase: "unsupported", current: "1.0.0", downloadPage: "p", location: "translocated" })!;
  expect(translocated.location).toBe("translocated");
  expect(appUpdateView(translocated)).toMatchObject({ label: "Move pacer to Applications", action: null, primary: null, download: true });
  expect(appUpdateView(translocated).detail).toContain("Applications folder");
  const readOnly = appUpdateView(at({ phase: "unsupported", location: "readOnly" }));
  expect(readOnly).toMatchObject({ action: null, download: true });
  expect(readOnly.detail).toContain("read-only disk");
  expect(parseAppUpdate({ phase: "unsupported", current: "1.0.0", downloadPage: "p", location: "elsewhere" })).not.toHaveProperty("location");
});

test("only an offered or failed update asks for attention", () => {

  expect(appUpdateAttention(null)).toBeNull();
  expect(appUpdateAttention(at({ phase: "available", version: "1.1.0" }))).toBe("available");
  expect(appUpdateAttention(at({ phase: "failed", version: "1.1.0" }))).toBe("failed");
  expect(appUpdateAttention(at({ phase: "failed" }))).toBeNull();
  expect(appUpdateAttention(at({ phase: "downloading", version: "1.1.0" }))).toBeNull();
});
