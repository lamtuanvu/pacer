// Captures what the TypeScript CLI prints for the review verbs the Rust CLI ports, on tasks it
// holds in a temporary home. Run from the repository root:
//   bun test/fixtures/cli-review/capture.ts > test/fixtures/cli-review/ts-output.json
// Paths are written as $PACER_HOME and $REPO; `crates/acceptance/tests/cli_review.rs` seeds the
// same tasks, runs the same commands against the Rust CLI and compares the three results.
import { mkdtempSync, mkdirSync, writeFileSync, rmSync, realpathSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const STRATEGY = "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";
// Fixed times keep the records the same on every run (the commands print none of them).
const SETTLED = 1_790_000_000;
const settled = (id: string, extra: Record<string, unknown> = {}) => ({
  id, rev: 1, state: "done", createdAt: SETTLED - 60, settledAt: SETTLED,
  brief: { repo: "$REPO", goal: `goal ${id}`, difficulty: "simple" },
  attempts: [{ startedAt: SETTLED - 60, endedAt: SETTLED, executor: "claude-code" }],
  executor: "claude-code", timeoutS: 1800, kind: "feature", requestedExecutor: null, ...extra,
});
const tasks = [
  settled("t-20261001-100000-0001"), settled("t-20261001-100000-0002"), settled("t-20261001-100000-0003"),
  settled("t-20261001-100000-0004"), settled("t-20261001-100000-0005"),
];
// A reviewed task settled long ago: `tasks prune` archives it, `tasks restore` brings it back.
const old = settled("t-20260701-100000-00a5", { createdAt: 1_780_000_000 - 60, settledAt: 1_780_000_000, review: { at: 1_780_000_060, accepted: true } });
// The same for the `--json` cases, which are compared by their shape, not their text.
const jsonTasks = [settled("t-20261001-100000-00f1"), settled("t-20261001-100000-00f2")];
const old2 = settled("t-20260702-100000-00b6", { createdAt: 1_780_100_000 - 60, settledAt: 1_780_100_000, review: { at: 1_780_100_060, accepted: true } });
const [A, B, C, D, E] = tasks.map(t => t.id);
const [F, G] = jsonTasks.map(t => t.id);
const cases: { name: string; args: string[]; home: "main" | "prune" | "prune_json"; shape?: boolean }[] = [
  { name: "request-review", args: ["task", "request-review", A, "--note", "please look"], home: "main" },
  { name: "review accept", args: ["review", B, "--accept", "--note", "fine"], home: "main" },
  { name: "review reject", args: ["review", C, "--reject"], home: "main" },
  { name: "dismiss known and unknown", args: ["dismiss", D, "t-none"], home: "main" },
  { name: "dismiss unknown", args: ["dismiss", "t-none"], home: "main" },
  { name: "review no verdict", args: ["review", E], home: "main" },
  { name: "review two verdicts", args: ["review", E, "--accept", "--reject"], home: "main" },
  { name: "review retry-on without executor", args: ["review", E, "--retry-on"], home: "main" },
  { name: "review unknown", args: ["review", "t-none", "--accept"], home: "main" },
  { name: "request-review unknown", args: ["task", "request-review", "t-none", "--note", "x"], home: "main" },
  { name: "request-review no note", args: ["task", "request-review", E], home: "main" },
  { name: "send unknown", args: ["send", "t-none", "hi"], home: "main" },
  { name: "send settled", args: ["send", E, "hi"], home: "main" },
  { name: "answer unknown", args: ["answer", "t-none", "hi"], home: "main" },
  { name: "answer settled", args: ["answer", E, "hi"], home: "main" },
  { name: "answer unknown question", args: ["answer", "q_abcdefghij", "hi"], home: "main" },
  { name: "restore unknown", args: ["tasks", "restore", "t-none"], home: "main" },
  { name: "prune dry run", args: ["tasks", "prune", "--dry-run"], home: "prune" },
  { name: "prune", args: ["tasks", "prune"], home: "prune" },
  { name: "prune again", args: ["tasks", "prune"], home: "prune" },
  { name: "restore", args: ["tasks", "restore", old.id], home: "prune" },
  { name: "request-review json", args: ["task", "request-review", F, "--note", "n", "--json"], home: "main", shape: true },
  { name: "review json", args: ["review", G, "--accept", "--json"], home: "main", shape: true },
  { name: "prune dry run json", args: ["tasks", "prune", "--dry-run", "--json"], home: "prune_json", shape: true },
  { name: "prune json", args: ["tasks", "prune", "--json"], home: "prune_json", shape: true },
  { name: "restore json", args: ["tasks", "restore", old2.id, "--json"], home: "prune_json", shape: true },
];

const root = realpathSync(mkdtempSync(join(tmpdir(), "pacer-cli-review-")));
const repo = join(root, "repo");
mkdirSync(repo);
for (const args of [["init", "-q"], ["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q", "--allow-empty", "-m", "init"]]) {
  Bun.spawnSync(["git", ...args], { cwd: repo });
}
const homes: Record<string, string> = {};
for (const [name, list] of [["main", [...tasks, ...jsonTasks]], ["prune", [old]], ["prune_json", [old2]]] as const) {
  const pacerHome = join(root, `pacer-${name}`);
  mkdirSync(join(pacerHome, "tasks"), { recursive: true, mode: 0o700 });
  writeFileSync(join(pacerHome, "strategy.yaml"), STRATEGY);
  for (const t of list) writeFileSync(join(pacerHome, "tasks", `${t.id}.json`), JSON.stringify(t, null, 2).replaceAll("$REPO", repo));
  homes[name] = pacerHome;
}
mkdirSync(join(root, "home"));
const fix = (text: string, name: string) => text.replaceAll(homes[name], "$PACER_HOME").replaceAll(repo, "$REPO");
const results = [];
for (const c of cases) {
  const env = { PATH: process.env.PATH ?? "", HOME: join(root, "home"), PACER_HOME: homes[c.home], PACER_LOGIN_ENV: "off", TZ: "UTC" };
  const proc = Bun.spawn(["bun", "src/cli.ts", ...c.args], { env, stdin: "ignore", stdout: "pipe", stderr: "pipe" });
  const [out, err] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text()]);
  await proc.exited;
  results.push({ name: c.name, home: c.home, args: c.args, shape: c.shape === true, code: proc.exitCode, stdout: fix(out, c.home), stderr: fix(err, c.home) });
}
rmSync(root, { recursive: true, force: true });
console.log(JSON.stringify({ strategy: STRATEGY, seed: { main: [...tasks, ...jsonTasks], prune: [old], prune_json: [old2] }, cases: results }, null, 2));
process.exit(0);
