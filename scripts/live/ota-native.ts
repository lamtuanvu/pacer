/** Fixture app environment and first-run state for `live app-update`. */
import { existsSync, lstatSync, mkdirSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import type { OtaRecord } from "./ota";
import { seedDiscoveryOff } from "./discovery-off";
import { ensureNotifierStubs } from "./core";
import { FIXTURE_IDENTIFIERS } from "../lib/desktop-identifiers";

/**
 * A fixture models an installed user who already finished first-run setup: the desktop
 * only installs or restarts a service after recorded consent (desktop/src-tauri/src/client.rs).
 */
export function seedFixtureConsent(state: Pick<OtaRecord, "pacerHome" | "currentApp">): void {
  const dir = join(state.pacerHome, "Library/Application Support", FIXTURE_IDENTIFIERS.desktop), file = join(dir, "consent.json");
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  seedDiscoveryOff(state.pacerHome);
  if (!existsSync(file)) writeFileSync(file, JSON.stringify({ at: new Date().toISOString().replace(/\.\d{3}Z$/, "Z"), path: false, keep: false }), { mode: 0o600, flag: "wx" });
  // Consent also linked the bundled CLI into ~/.local/bin; without it the desktop asks to relink.
  const bin = join(state.pacerHome, ".local/bin"), link = join(bin, "pacer");
  mkdirSync(bin, { recursive: true, mode: 0o700 });
  if (!lstatExists(link)) symlinkSync(join(state.currentApp, "Contents/Resources/pacer"), link);
}
function lstatExists(path: string): boolean {
  try { lstatSync(path); return true; } catch { return false; }
}
/** Every pacer run and desktop launch of the fixture goes through this env, so the recording notifier stubs (state.root/notifier) are installed here, before any child starts, and lead PATH. */
export function fixtureEnvironment(state: OtaRecord): Record<string, string> {
  const stubBin = ensureNotifierStubs(join(state.root, "notifier"));
  return { HOME: state.pacerHome, PACER_HOME: state.pacerHome, PACER_PORT: String(state.innerPort), PACER_DISCOVERY: "off", PATH: `${stubBin}:/usr/bin:/bin:/usr/sbin:/sbin` };
}
