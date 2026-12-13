// Uses the production TS supervisor and version writer to reproduce upgrade evidence.
import { startRun } from "../../../src/supervisor/run";
import { join } from "node:path";
import { chmodSync, writeFileSync } from "node:fs";
const [dir, mode] = process.argv.slice(2);
const host = join(process.env.HOME!, "legacy-host");
writeFileSync(host, '#!/bin/sh\nexec "$LEGACY_BUN" "$LEGACY_HOST_SOURCE" "$@"\n');
chmodSync(host, 0o700);
process.env.PACER_SESSION_HOST = host;
const result = startRun({ dir, argv: ["/bin/sh", "-c", "trap 'echo legacy-cleanup; exit 0' TERM; echo ready; while :; do :; done"], cwd: process.env.HOME!, session: "interactive", interactionMode: "conversation", env: {
  PATH: "/bin:/usr/bin", HOME: process.env.HOME, PACER_HOME: process.env.PACER_HOME,
  PACER_LOGIN_ENV: "off", LEGACY_MODE: mode, LEGACY_BUN: process.execPath,
  LEGACY_HOST_SOURCE: join(import.meta.dir, "host.ts"),
}});
if ("error" in result) throw new Error(result.error);
console.log(result.pid);
