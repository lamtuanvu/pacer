// Captures what the TypeScript CLI prints for the housekeeping verbs the Rust CLI ports (`clean`,
// `report`, `report-limit`, `config`), on tasks and worktrees it holds in a temporary home. Run
// from the repository root:
//   bun test/fixtures/cli-housekeeping/capture.ts > test/fixtures/cli-housekeeping/ts-output.json
// Paths are written as $PACER_HOME and $REPO. `crates/acceptance/tests/cli_housekeeping.rs` seeds
// the same tasks and worktrees, runs the same commands against the Rust CLI and compares.
import { mkdtempSync, mkdirSync, writeFileSync, rmSync, realpathSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { taskWorktreePath } from "../../../src/supervisor/worktree";

const STRATEGY = "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";
const SETTLED = 1_790_000_000;
// `worktree` names what the seed gives the task: a clean worktree, one with an untracked file, or none.
const task = (id: string, extra: Record<string, unknown> = {}) => ({
  id, rev: 1, state: "done", createdAt: SETTLED - 60, settledAt: SETTLED,
  brief: { repo: "$REPO", goal: `goal ${id}`, difficulty: "simple" },
  attempts: [{ startedAt: SETTLED - 60, endedAt: SETTLED, executor: "claude-code" }],
  executor: "claude-code", timeoutS: 1800, kind: "feature", requestedExecutor: null, ...extra,
});
const reviewed = { review: { at: SETTLED + 60, accepted: true } };
const id = (n: string) => `t-20261001-100000-${n}`;
// Homes: each group runs its commands in order against one home.
const homes: Record<string, { tasks: { task: Record<string, unknown>; worktree?: "clean" | "dirty" }[] }> = {
  empty: { tasks: [] },
  dry: { tasks: [{ task: task(id("0001"), reviewed), worktree: "clean" }, { task: task(id("0002"), { dismissed: SETTLED + 60 }), worktree: "clean" }] },
  sweep: { tasks: [
    { task: task(id("0011"), reviewed), worktree: "clean" },
    { task: task(id("0012"), reviewed), worktree: "dirty" },
    { task: task(id("0013")), worktree: "clean" },
  ] },
  json: { tasks: [{ task: task(id("0021"), reviewed), worktree: "clean" }, { task: task(id("0022"), reviewed), worktree: "dirty" }] },
  main: { tasks: [{ task: task(id("0031")) }] },
  cfg: { tasks: [] },
};
const cases: { name: string; args: string[]; home: string; shape?: boolean; env?: Record<string, string> }[] = [
  { name: "clean nothing", args: ["clean"], home: "empty" },
  { name: "clean nothing json", args: ["clean", "--json"], home: "empty" },
  { name: "clean dry run", args: ["clean", "--dry-run"], home: "dry" },
  { name: "clean dry run json", args: ["clean", "--dry-run", "--json"], home: "dry" },
  { name: "clean sweep", args: ["clean"], home: "sweep" },
  { name: "clean again", args: ["clean"], home: "sweep" },
  { name: "clean force", args: ["clean", "--force"], home: "sweep" },
  { name: "clean json", args: ["clean", "--json"], home: "json" },
  { name: "clean force json", args: ["clean", "--force", "--json"], home: "json" },
  { name: "report-limit until", args: ["report-limit", "claude-code", "--until", "1790000000"], home: "main" },
  { name: "report-limit account", args: ["report-limit", "codex", "--until", "1790000500"], home: "main" },
  { name: "report-limit unknown", args: ["report-limit", "nope", "--until", "1790000000"], home: "main" },
  { name: "report-limit bad until", args: ["report-limit", "claude-code", "--until", "soon"], home: "main" },
  { name: "report no task", args: ["report", "--outcome", "done", "--summary", "x"], home: "main" },
  { name: "report unknown task", args: ["report", "--task", id("9999"), "--outcome", "done", "--summary", "x"], home: "main" },
  { name: "report settled task", args: ["report", "--task", id("0031"), "--outcome", "done", "--summary", "x"], home: "main" },
  { name: "report bad id", args: ["report", "--task", "a b", "--outcome", "done", "--summary", "x"], home: "main" },
  { name: "report as executor", args: ["report", "--task", id("0031"), "--outcome", "done", "--summary", "x"], home: "main", env: { PACER_ROLE: "executor" } },
  { name: "config get key", args: ["config", "get", "update_check"], home: "cfg" },
  { name: "config get key json", args: ["config", "get", "update_check", "--json"], home: "cfg" },
  { name: "config get unknown", args: ["config", "get", "bogus"], home: "cfg" },
  { name: "config set", args: ["config", "set", "update_check", "false"], home: "cfg" },
  { name: "config get after set", args: ["config", "get", "update_check"], home: "cfg" },
  { name: "config set number", args: ["config", "set", "task_retention_days", "30"], home: "cfg" },
  { name: "config set refused", args: ["config", "set", "update_check", "maybe"], home: "cfg" },
  { name: "config set unknown key", args: ["config", "set", "bogus", "1"], home: "cfg" },
  { name: "config get all json", args: ["config", "get", "--json"], home: "cfg", shape: true },
  { name: "config migrate", args: ["config", "migrate"], home: "cfg" },
  { name: "config usage", args: ["config"], home: "cfg" },
  { name: "config set no value", args: ["config", "set", "update_check"], home: "cfg" },
  { name: "config unknown action", args: ["config", "frob"], home: "cfg" },
];

const root = realpathSync(mkdtempSync(join(tmpdir(), "pacer-cli-housekeeping-")));
const repo = join(root, "repo");
mkdirSync(repo);
const git = (cwd: string, ...args: string[]) => Bun.spawnSync(["git", "-c", "user.name=t", "-c", "user.email=t@example.com", ...args], { cwd });
git(repo, "init", "-q"); git(repo, "commit", "-q", "--allow-empty", "-m", "init");
const paths: Record<string, string> = {};
const seed: Record<string, { task: Record<string, unknown>; worktree?: string }[]> = {};
for (const [name, home] of Object.entries(homes)) {
  const pacerHome = join(root, `pacer-${name}`);
  mkdirSync(join(pacerHome, "tasks"), { recursive: true, mode: 0o700 });
  writeFileSync(join(pacerHome, "strategy.yaml"), STRATEGY);
  paths[name] = pacerHome;
  seed[name] = [];
  for (const t of home.tasks) {
    const record: Record<string, unknown> = JSON.parse(JSON.stringify(t.task).replaceAll("$REPO", repo));
    if (t.worktree) {
      const wt = taskWorktreePath({ pacerHome } as never, repo, String(record.id));
      git(repo, "worktree", "add", "-q", "-b", `pacer/${record.id}`, wt, "HEAD");
      if (t.worktree === "dirty") writeFileSync(join(wt, "dirty.txt"), "uncommitted\n");
      record.run = { mode: "new", workdir: wt };
    }
    writeFileSync(join(pacerHome, "tasks", `${record.id}.json`), JSON.stringify(record, null, 2));
    seed[name].push({ task: t.task, worktree: t.worktree });
  }
}
mkdirSync(join(root, "home"));
const fix = (text: string, name: string) => text.replaceAll(paths[name], "$PACER_HOME").replaceAll(repo, "$REPO");
const results = [];
for (const c of cases) {
  const env = { PATH: process.env.PATH ?? "", HOME: join(root, "home"), PACER_HOME: paths[c.home], PACER_LOGIN_ENV: "off", TZ: "UTC", ...(c.env ?? {}) };
  const proc = Bun.spawn(["bun", "src/cli.ts", ...c.args], { env, stdin: "ignore", stdout: "pipe", stderr: "pipe" });
  const [out, err] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text()]);
  await proc.exited;
  results.push({ name: c.name, home: c.home, args: c.args, env: c.env ?? {}, shape: c.shape === true, code: proc.exitCode, stdout: fix(out, c.home), stderr: fix(err, c.home) });
}
rmSync(root, { recursive: true, force: true });
console.log(JSON.stringify({ strategy: STRATEGY, seed, cases: results }, null, 2));
process.exit(0);
