// Captures what the TypeScript CLI prints for the `pacer dispatch` family, in a temporary home with
// no service (the operations run in process). Run from the repository root:
//   bun test/fixtures/cli-dispatch/capture.ts > test/fixtures/cli-dispatch/ts-output.json
// Work ids are written as $I1, $I2 (in the order they first appear); paths as $REPO.
// `crates/acceptance/tests/cli_dispatch.rs` runs the same commands, in order, against the Rust CLI.
// `mode` says how the test compares stdout: `exact` (after ids and times are normalised), `shape`
// (the keys and value types, for output that depends on the machine's installed agents) or
// `head` (the first line).
import { mkdtempSync, mkdirSync, writeFileSync, rmSync, realpathSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";

const STRATEGY = "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";
type Case = { name: string; args: string[]; mode?: "exact" | "shape" | "head"; env?: Record<string, string> };
const cases: Case[] = [
  { name: "submit", args: ["dispatch", "submit", "--repo", "$REPO", "--goal", "do x"], mode: "shape" },
  { name: "submit all options", args: ["dispatch", "submit", "--repo", "$REPO", "--goal", "second", "--title", "tt", "--kind", "feature", "--priority", "3", "--tools", "--min-tier", "medium", "--allow-delegation", "--acceptance", "true", "--acceptance-timeout-min", "5", "--context", "ctx", "--constraints", "con", "--request-id", "rr1"], mode: "shape" },
  { name: "submit bad tier", args: ["dispatch", "submit", "--repo", "$REPO", "--goal", "g", "--min-tier", "high"] },
  { name: "submit bad priority", args: ["dispatch", "submit", "--repo", "$REPO", "--goal", "g", "--priority", "abc"] },
  { name: "submit no repo", args: ["dispatch", "submit", "--goal", "g"] },
  { name: "submit no goal", args: ["dispatch", "submit", "--repo", "$REPO"] },
  { name: "list", args: ["dispatch", "list"] },
  { name: "list json", args: ["dispatch", "list", "--json"] },
  { name: "list roots queued", args: ["dispatch", "list", "--relation", "roots", "--state", "queued"] },
  { name: "list done", args: ["dispatch", "list", "--state", "done"] },
  { name: "list bad state", args: ["dispatch", "list", "--state", "bogus"] },
  { name: "list positional", args: ["dispatch", "list", "extra"] },
  { name: "list unknown option", args: ["dispatch", "list", "--bogus"] },
  { name: "list missing value", args: ["dispatch", "list", "--state"] },
  { name: "list option as value", args: ["dispatch", "list", "--state", "--json"] },
  { name: "list duplicate", args: ["dispatch", "list", "--json", "--json"] },
  { name: "list inline value", args: ["dispatch", "list", "--state=queued"] },
  { name: "tree", args: ["dispatch", "tree", "--id", "$I1"] },
  { name: "tree json", args: ["dispatch", "tree", "--id", "$I1", "--json"] },
  { name: "tree unknown", args: ["dispatch", "tree", "--id", "nope"] },
  { name: "tree no id", args: ["dispatch", "tree"] },
  { name: "events", args: ["dispatch", "events", "--id", "$I1"] },
  { name: "events after", args: ["dispatch", "events", "--id", "$I1", "--after", "2"] },
  { name: "events bad after", args: ["dispatch", "events", "--id", "$I1", "--after", "abc"] },
  { name: "models", args: ["dispatch", "models"], mode: "shape" },
  { name: "analytics", args: ["dispatch", "analytics", "--repo", "$REPO"] },
  { name: "analytics all", args: ["dispatch", "analytics"] },
  { name: "analytics kind", args: ["dispatch", "analytics", "--kind", "feature"] },
  { name: "enforcement", args: ["dispatch", "enforcement", "--repo", "$REPO"], mode: "shape" },
  { name: "enforcement no repo", args: ["dispatch", "enforcement"] },
  { name: "probe no executor", args: ["dispatch", "probe", "--repo", "$REPO"] },
  { name: "probe no repo", args: ["dispatch", "probe", "--executor", "claude-code"] },
  { name: "preview", args: ["dispatch", "preview", "--repo", "$REPO", "--goal", "do x"], mode: "head" },
  { name: "preview json", args: ["dispatch", "preview", "--repo", "$REPO", "--goal", "do x", "--json"], mode: "shape" },
  { name: "preview no goal", args: ["dispatch", "preview", "--repo", "$REPO"] },
  { name: "preview unknown option", args: ["dispatch", "preview", "--repo", "$REPO", "--goal", "x", "--bogus"] },
  { name: "preview positional", args: ["dispatch", "preview", "--repo", "$REPO", "--goal", "x", "extra"] },
  { name: "preview unknown executor option", args: ["dispatch", "preview", "--repo", "$REPO", "--goal", "x", "--executor", "y"] },
  { name: "refresh", args: ["dispatch", "refresh"], mode: "shape" },
  { name: "wait", args: ["dispatch", "wait", "--id", "$I1", "--timeout", "1"], mode: "shape" },
  { name: "wait unknown", args: ["dispatch", "wait", "--id", "nope", "--timeout", "1"] },
  { name: "wait too long", args: ["dispatch", "wait", "--id", "$I1", "--timeout", "9999"] },
  { name: "wait no id", args: ["dispatch", "wait"] },
  { name: "retry", args: ["dispatch", "retry", "--id", "$I1", "--request-id", "r1"] },
  { name: "retry no request id", args: ["dispatch", "retry", "--id", "$I1"] },
  { name: "retry unknown", args: ["dispatch", "retry", "--id", "nope", "--request-id", "r1"] },
  { name: "answer", args: ["dispatch", "answer", "--id", "$I1", "--request-id", "r1", "--text", "hi"] },
  { name: "answer no text", args: ["dispatch", "answer", "--id", "$I1", "--request-id", "r1"] },
  { name: "review", args: ["dispatch", "review", "--id", "$I1", "--accept"] },
  { name: "review reject note", args: ["dispatch", "review", "--id", "$I1", "--reject", "--note", "no", "--expect-rev", "99"] },
  { name: "review both", args: ["dispatch", "review", "--id", "$I1", "--accept", "--reject"] },
  { name: "review neither", args: ["dispatch", "review", "--id", "$I1"] },
  { name: "review unknown", args: ["dispatch", "review", "--id", "nope", "--accept"] },
  { name: "dependencies", args: ["dispatch", "dependencies", "--id", "$I1", "--expect-rev", "99", "--depends-on", "nope"] },
  { name: "dependencies none", args: ["dispatch", "dependencies", "--id", "$I1", "--expect-rev", "99"] },
  { name: "dependencies no rev", args: ["dispatch", "dependencies", "--id", "$I1"] },
  { name: "waive", args: ["dispatch", "waive", "--id", "$I1", "--dependency", "nope", "--reason", "why", "--expect-rev", "99"] },
  { name: "waive no reason", args: ["dispatch", "waive", "--id", "$I1", "--dependency", "d", "--expect-rev", "1"] },
  { name: "stop stale", args: ["dispatch", "stop", "--id", "$I1", "--expect-rev", "99"] },
  { name: "stop", args: ["dispatch", "stop", "--id", "$I1"], mode: "shape" },
  { name: "list after stop", args: ["dispatch", "list", "--state", "stopped"] },
  { name: "tree after stop", args: ["dispatch", "tree", "--id", "$I1"] },
  { name: "retry stopped", args: ["dispatch", "retry", "--id", "$I1", "--request-id", "r2"], mode: "shape" },
  { name: "tree after retry", args: ["dispatch", "tree", "--id", "$I1"] },
  { name: "probe", args: ["dispatch", "probe", "--repo", "$REPO", "--executor", "claude-code"], mode: "shape" },
  { name: "learning reset", args: ["dispatch", "learning-reset", "--repo", "$REPO"] },
  { name: "learning reset exclude", args: ["dispatch", "learning-reset", "--repo", "$REPO", "--exclude"] },
  { name: "learning reset no repo", args: ["dispatch", "learning-reset"] },
  { name: "analytics after reset", args: ["dispatch", "analytics", "--repo", "$REPO"] },
  { name: "child no grant", args: ["dispatch", "child", "--goal", "x", "--request-id", "r1"] },
  { name: "child no request id", args: ["dispatch", "child", "--goal", "x"] },
  { name: "usage", args: ["dispatch"] },
  { name: "unknown sub", args: ["dispatch", "bogus"] },
  { name: "unknown sub with option", args: ["dispatch", "bogus", "--bogus"] },
  { name: "positional after sub", args: ["dispatch", "tree", "x", "--id", "$I1"] },
  { name: "executor role", args: ["dispatch", "list"], env: { PACER_ROLE: "executor" } },
  { name: "orchestrator role", args: ["dispatch", "list"], env: { PACER_ROLE: "orchestrator" } },
];

const root = realpathSync(mkdtempSync(join(tmpdir(), "pacer-cli-dispatch-")));
const repo = join(root, "repo");
mkdirSync(repo);
const git = (...args: string[]) => Bun.spawnSync(["git", "-c", "user.name=t", "-c", "user.email=t@example.com", ...args], { cwd: repo });
git("init", "-q"); git("commit", "-q", "--allow-empty", "-m", "init");
const pacerHome = join(root, "pacer");
mkdirSync(pacerHome, { recursive: true, mode: 0o700 });
writeFileSync(join(pacerHome, "strategy.yaml"), STRATEGY);
mkdirSync(join(root, "home"));
// Only the tools the CLI itself needs: no installed agent changes what the operations report.
const bin = join(root, "bin");
mkdirSync(bin);
const PATH = `${bin}:/usr/bin:/bin:${dirname(process.execPath)}`;
const ids: string[] = [];
const idPattern = /t-\d{8}-\d{6}-[0-9a-f]{4}/g;
const fix = (text: string) => {
  for (const id of text.match(idPattern) ?? []) if (!ids.includes(id)) ids.push(id);
  let out = text.replaceAll(repo, "$REPO").replaceAll(pacerHome, "$PACER_HOME");
  ids.forEach((id, i) => { out = out.replaceAll(id, `$I${i + 1}`); });
  return out;
};
const results = [];
for (const c of cases) {
  const args = c.args.map(a => a === "$REPO" ? repo : a.replace(/^\$I(\d+)$/, (_, n) => ids[Number(n) - 1] ?? "nope"));
  const env = { PATH, HOME: join(root, "home"), PACER_HOME: pacerHome, PACER_LOGIN_ENV: "off", TZ: "UTC", ...(c.env ?? {}) };
  const proc = Bun.spawn(["bun", "src/cli.ts", ...args], { env, stdin: "ignore", stdout: "pipe", stderr: "pipe" });
  const [out, err] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text()]);
  await proc.exited;
  results.push({ name: c.name, args: c.args, env: c.env ?? {}, mode: c.mode ?? "exact", code: proc.exitCode, stdout: fix(out), stderr: fix(err) });
}
rmSync(root, { recursive: true, force: true });
console.log(JSON.stringify({ strategy: STRATEGY, cases: results }, null, 2));
process.exit(0);
