import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";

/**
 * A fixture home starts with LAN discovery off. Discovery is on in a fresh home, and a fixture service
 * that launchd starts reads only its plist environment and its home, so the home says off. An
 * existing state file is left alone.
 */
export function seedDiscoveryOff(home: string): void {
  const dir = join(home, "discovery"), file = join(dir, "state.json");
  if (existsSync(file)) return;
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  writeFileSync(file, JSON.stringify({ rev: 0, networksRev: 0, enabled: false, networks: {}, silenced: {}, seen: {}, prompts: [] }, null, 2) + "\n", { mode: 0o600, flag: "wx" });
}
