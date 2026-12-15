// Captures `ts-parts.json` from the TypeScript owner: `HOME=<temp> bun test/fixtures/snapshot-native/capture.ts > test/fixtures/snapshot-native/ts-parts.json`.
import { mkdtempSync, mkdirSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fakeCtx } from "../../helpers";
import { snapshotProbeParts } from "../../../src/api/snapshot-probe-bridge";

const home = mkdtempSync(join(tmpdir(), "snapshot-parts-"));
mkdirSync(join(home, ".pacer"), { recursive: true });
const strategy = "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\nexecution:\n  local_load_limit: 1000000\n  local_memory_pressure_limit: off\n";
writeFileSync(join(home, ".pacer/strategy.yaml"), strategy);
const ctx = fakeCtx({ home, now: 1_800_000_000 });
const parts = await snapshotProbeParts(ctx, { status: false });
const { machine, service, policy, desktopUpdates } = parts as Record<string, unknown>;
// Volatile host values are replaced by one placeholder each; the key order and every stable
// value stay byte-for-byte what the TypeScript owner wrote.
const m = machine as Record<string, unknown>;
m.os = "<os>"; m.arch = "<arch>"; m.memoryPressure = "<pressure>"; m.loadPerCore = "<load>";
const sv = service as Record<string, unknown>;
sv.version = "<version>"; sv.pid = 0; sv.startedAt = 0;
console.log(JSON.stringify({ strategy, machine, service, policy, desktopUpdates }, null, 2));
