/**
 * Drives the running app-update fixture's main window through the accessibility helper:
 * `bun app-update-ui.ts <id> texts | click <name> | capture <png> [light|dark]`.
 * The window is found by the lease's own executable, never another pacer.
 */
import { join } from "node:path";
import { lease } from "./app-update";
import { desktopControls } from "./desktop-controls";

const [id, action, ...rest] = process.argv.slice(2);
if (!id || !action) throw Error("usage: app-update-ui <id> texts|click <name>|capture <png> [light|dark]");
const shell = join(lease(id).currentApp, "Contents/MacOS/pacer");
// A relaunched app carries a route argument after the executable.
const pids = Bun.spawnSync(["/usr/bin/pgrep", "-f", `^${shell}( |$)`], { stdout: "pipe" }).stdout.toString().trim().split("\n").filter(Boolean).map(Number);
if (pids.length !== 1) throw Error(`Expected one fixture desktop, found ${pids.length}`);
const ui = await desktopControls(pids[0]!);
if (action === "texts") {
  // The web view exposes its contents once the window is active.
  await ui.activate(); await Bun.sleep(1500);
  console.log(JSON.stringify(await ui.texts(), null, 1));
}
else if (action === "click") { await ui.click(rest.join(" ")); console.log(`clicked ${rest.join(" ")}`); }
else if (action === "capture") { await ui.capture(rest[0]!, (rest[1] as "light" | "dark") ?? "light"); console.log(rest[0]); }
else throw Error("Unsupported action");
