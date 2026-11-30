import { readFileSync } from "node:fs";
import { join } from "node:path";
import type { CliCase, GoldenReply } from "../../cli";

/** The fixture snapshot the TS frame goldens render (`pacer dashboard --once`). */
const snapshot = readFileSync(
  join(import.meta.dir, "../../../../test/fixtures/ui/snapshot.json"),
  "utf8",
);
const settings = readFileSync(
  join(import.meta.dir, "../../../../test/fixtures/ui/tui-settings.json"),
  "utf8",
);
const taskGet = readFileSync(
  join(import.meta.dir, "../../../../test/fixtures/ui/task-get.json"),
  "utf8",
);

const fixture = (): GoldenReply[] => [
  {
    op: "snapshot",
    params: {},
    path: "/v3/snapshot",
    result: { protocol: "3.0.0", seq: 120, snapshot: JSON.parse(snapshot) },
  },
  { op: "client.register", params: {}, result: { client_id: "golden", lease_s: 45 } },
  { op: "update.check", params: {}, result: JSON.parse(settings).update?.value ?? {} },
  { op: "task.get", params: {}, result: JSON.parse(taskGet) },
];

/**
 * The liveness token carries wall-clock time and a transport glyph; both are
 * environment-dependent, so pin the clock and then drop the token. The frame
 * body, tabs, footer and keys are compared byte-for-byte.
 */
const normalize: [string, string][] = [
  [String.raw`(?:●|○) (?:live|local) \d{1,2}:\d{2}`, "LIVENESS"],
  [String.raw`[ ]*LIVENESS`, ""],
  // The fixture's reset date is rendered in the host time zone and clipped.
  [String.raw`resets \d+ \w+ \d+ \d…`, "resets DATE…"],
];

/** `--once` cases; the fake service returns the fixture snapshot and details. */
export const cases: CliCase[] = [
  { name: "dashboard-once", argv: ["dashboard", "--once"], home: "basic", service: "fake", replies: fixture(), normalize },
  {
    name: "dashboard-once-review",
    argv: ["dashboard", "--once", "--screen", "review", "--width", "80"],
    home: "basic",
    service: "fake",
    replies: fixture(),
    normalize,
  },
  {
    name: "dashboard-once-settings",
    argv: ["dashboard", "--once", "--screen", "settings"],
    home: "basic",
    service: "fake",
    replies: fixture(),
    normalize,
  },
  { name: "dashboard-once-width-39", argv: ["dashboard", "--once", "--width", "39"], home: "basic", service: "none" },
  { name: "dashboard-screen-without-once", argv: ["dashboard", "--screen", "review"], home: "basic", service: "none" },
  { name: "dashboard-no-tty", argv: ["dashboard"], home: "basic", service: "none" },
];
