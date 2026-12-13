// Uses the production TS supervisor and version writer to reproduce upgrade evidence.
import { startRun } from "../../../src/supervisor/run";
import { join } from "node:path";
import { chmodSync, writeFileSync, readFileSync } from "node:fs";
const [dir, mode] = process.argv.slice(2);
const host = join(process.env.HOME!, "legacy-host");
writeFileSync(host, '#!/bin/sh\nexec "$LEGACY_BUN" "$LEGACY_HOST_SOURCE" "$@" 2> "$HOME/legacy-errors"\n');
chmodSync(host, 0o700);
process.env.PACER_SESSION_HOST = host;
const result = startRun({ dir, argv: ["/bin/sh", "-c", "trap '' TERM; echo ready > \"$HOME/ready\"; while [ -d \"$HOME\" ] && [ ! -f \"$HOME/release\" ]; do /bin/sleep 0.05; done"], cwd: process.env.HOME!, session: "interactive", interactionMode: "conversation", env: {
  PATH: "/bin:/usr/bin", HOME: process.env.HOME, TMPDIR: process.env.HOME, PACER_HOME: process.env.PACER_HOME,
  PACER_LOGIN_ENV: "off", LEGACY_MODE: mode, LEGACY_BUN: process.execPath,
  LEGACY_HOST_SOURCE: join(import.meta.dir, "host.ts"),
}});
if ("error" in result) throw new Error(result.error);
console.log(result.pid);

// Real TS metadata writer; damage only the saved evidence in refusal scenarios.
const deadline = Date.now() + 10000;
while (!Bun.file(join(dir, "child")).size || !Bun.file(join(process.env.HOME!, "ready")).size) {
  if (Date.now() > deadline) throw Error("legacy host readiness timed out");
  await Bun.sleep(20);
}
if (mode === "unverifiable") {
  const file = join(dir, "session.version");
  const saved = JSON.parse(readFileSync(file, "utf8")); delete saved.identity;
  writeFileSync(file, JSON.stringify(saved));
}
if (mode === "child-mismatch") writeFileSync(join(dir, "started"), String(Date.now()/1000 + 3600));

if (mode === "sibling-recorded") {
  writeFileSync(join(dir, "child"), readFileSync(join(process.env.HOME!, "sibling")));
}
