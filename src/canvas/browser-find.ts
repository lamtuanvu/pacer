// Finds a Chromium-family browser installed on this machine, for board screenshots. Nothing is ever downloaded.
import { accessSync, constants, statSync } from "node:fs";
import { isAbsolute, join } from "node:path";

const APPS = ["Google Chrome", "Chromium", "Microsoft Edge", "Brave Browser"];
const LINUX = [
  "/usr/bin/google-chrome-stable", "/usr/bin/google-chrome", "/usr/bin/chromium", "/usr/bin/chromium-browser", "/snap/bin/chromium",
  "/usr/bin/microsoft-edge-stable", "/usr/bin/microsoft-edge", "/usr/bin/brave-browser", "/usr/bin/brave-browser-stable",
];

function usable(path: string): boolean {
  try {
    accessSync(path, constants.X_OK);
    return isAbsolute(path) && statSync(path).isFile();
  } catch { return false; }
}

/** The browser's program, or null. PACER_CANVAS_BROWSER decides alone when set: one that is not a program means no browser. */
export function findBrowser(env: Record<string, string | undefined>, platform: NodeJS.Platform): string | null {
  const chosen = env.PACER_CANVAS_BROWSER;
  if (chosen !== undefined) return usable(chosen) ? chosen : null;
  const dirs = platform === "darwin" ? ["/Applications", ...(env.HOME ? [join(env.HOME, "Applications")] : [])] : [];
  const known = platform === "linux" ? LINUX : dirs.flatMap(dir => APPS.map(app => join(dir, `${app}.app/Contents/MacOS/${app}`)));
  return known.find(usable) ?? null;
}
