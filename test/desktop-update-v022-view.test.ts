import { expect, test } from "bun:test";
import { appManagedStatus, LATEST_RELEASE_URL } from "../src/update/desktop-status";
import { desktopUpdateIndicator, desktopUpdateView, updateNotice } from "./fixtures/desktop-update/v0.22.0-update-view";

// API-2: an app from 0.22.x still renders `desktop.update.status` with its frozen view.
test("a 0.22 app shows the app-managed status as quiet guidance with the way to the latest app", () => {
  const status = appManagedStatus("install-1", "0.24.0");
  const view = desktopUpdateView(status);
  // Neutral, no button: nothing to click that the service would refuse.
  expect(view.tone).toBe("neutral");
  expect(view.action).toBeNull();
  expect(view.primary).toBeNull();
  expect(view.cancellable).toBe(false);
  expect(view.label).toBe("Not checked yet");
  // Its Settings page prints the hint below the view: the way out for an app that can't update itself.
  expect(status.error?.hint).toContain("Settings > Updates");
  expect(status.error?.hint).toContain(LATEST_RELEASE_URL);
  // Nothing calls for attention in the tray or offers a restart notice.
  expect(desktopUpdateIndicator([status])).toBeNull();
  expect(updateNotice([status], new Set())).toBeNull();
});
