import {expect, test} from "bun:test";
import {execFileSync} from "node:child_process";
import {existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync} from "node:fs";
import {tmpdir} from "node:os";
import {join} from "node:path";
import {callOp} from "../src/api/ops";
import {toApiError} from "../src/api/errors";
import {fakeCtx, realRun} from "./helpers";
import {type Case, differential, front, rows} from "./native-repo-front-door";

let binary: string;
function driver() {
  if (!binary) {
    execFileSync("cargo", ["build", "-q", "-p", "pacer-server", "--example", "config_ops_diff", "--locked"]);
    const metadata = JSON.parse(execFileSync("cargo", ["metadata", "--no-deps", "--format-version", "1", "--locked"]).toString());
    binary = join(metadata.target_directory, "debug/examples/config_ops_diff");
  }
  return binary;
}
const NOW = 1_700_000_000.5;
const FILES = ["state/repos.json", "state/repo-paths.json", "project-strategies.json"];
const read = (home: string, file: string) => existsSync(join(home, file)) ? readFileSync(join(home, file), "utf8") : null;
const events = (home: string) => (read(home, "link/outbox.jsonl") ?? "").trim().split("\n").filter(Boolean).map(line => {
  const {envelope} = JSON.parse(line);
  if (envelope.type === "entity" && envelope.data.kind === "activity") { delete envelope.data.id; delete envelope.data.value.id; }
  return envelope;
});
const git = (cwd: string, ...args: string[]) => execFileSync("git", ["-c", "user.email=t@t", "-c", "user.name=t", ...args], {cwd, stdio: "ignore"});

type Step = {op: string; params: unknown; now?: number};
type Setup = (home: string) => void;

/**
 * Runs the steps through TypeScript, then rebuilds the same home and runs them through the
 * native driver: `local:` keys hash the checkout path, so both sides need the same paths.
 * Results (in key order), registry files and outbox events must match byte for byte.
 */
async function compare(steps: Step[], setup: Setup = () => {}) {
  const home = mkdtempSync(join(tmpdir(), "native-ra-"));
  const params = (step: Step) => JSON.parse(JSON.stringify(step.params ?? null).replaceAll("$HOME", home));
  setup(home);
  const expected: unknown[] = [];
  for (const step of steps) {
    const ctx = fakeCtx({pacerHome: home, home, now: step.now ?? NOW, env: {}, run: realRun});
    try { expected.push({result: await callOp(ctx, step.op, params(step))}); } catch (error) { expected.push({error: toApiError(error)}); }
  }
  const files = FILES.map(file => read(home, file)), outbox = events(home);
  rmSync(home, {recursive: true, force: true});
  mkdirSync(home);
  setup(home);
  const input = steps.map(step => JSON.stringify({op: step.op, params: params(step), home, now: step.now ?? NOW})).join("\n") + "\n";
  const actual = execFileSync(driver(), [], {input}).toString().trim().split("\n").map(line => JSON.parse(line));
  const label = JSON.stringify(steps);
  expect(JSON.stringify(actual), label).toBe(JSON.stringify(expected));
  FILES.forEach((file, i) => expect(read(home, file), `${label}: ${file}`).toBe(files[i]));
  expect(events(home), `${label}: events`).toEqual(outbox);
}

const STRATEGY = "planner: claude-code\nproviders:\n  claude-code: {}\n  codex: {}\n  cursor: {}\n";
function checkout(home: string, name: string, origin?: string) {
  const repo = join(home, name);
  mkdirSync(repo, {recursive: true});
  git(repo, "init", "-q", "-b", "main");
  git(repo, "commit", "-q", "--allow-empty", "-m", "x");
  if (origin) git(repo, "remote", "add", "origin", origin);
  return repo;
}
/** An origin checkout with a linked worktree and a subdirectory, a local checkout, a plain folder and a symlink. */
function repos(home: string) {
  writeFileSync(join(home, "strategy.yaml"), STRATEGY);
  const app = checkout(home, "app", "git@GitHub.com:Acme/App.git");
  mkdirSync(join(app, "sub"));
  git(app, "worktree", "add", "-q", join(home, "app-wt"));
  checkout(home, "tool");
  const upstream = checkout(home, "fork");
  git(upstream, "remote", "add", "upstream", "https://github.com/acme/fork.git");
  checkout(home, "mirror", "file:///srv/mirror.git");
  checkout(home, "web", "https://gitlab.com/acme/app.git");
  mkdirSync(join(home, "plain"));
  symlinkSync(join(home, "app"), join(home, "link"));
  mkdirSync(join(home, "unborn"));
  git(join(home, "unborn"), "init", "-q", "-b", "main");
}
/** A registry that already names the local checkout and an unrelated repository. */
function registered(home: string) {
  repos(home);
  mkdirSync(join(home, "state"), {recursive: true});
  const tool = execFileSync("git", ["-C", join(home, "tool"), "rev-parse", "--show-toplevel"]).toString().trim();
  writeFileSync(join(home, "state/repos.json"), JSON.stringify({
    "/srv/other": {key: "github.com/acme/other", path: "/srv/other", lastUsed: 1_699_999_000},
    [tool]: {key: "github.com/acme/tool", path: tool, lastUsed: 1_699_999_500.25},
  }));
  writeFileSync(join(home, "state/repo-paths.json"), JSON.stringify({"/srv/other-wt": "/srv/other"}));
}
const add = (path: string, now?: number): Step => ({op: "repo.add", params: {path}, now});

test("native repo.add matches TypeScript identity, registration files and errors", async () => {
  const cases: [Step[], Setup?][] = [
    [[add("$HOME/app")], repos],
    [[add("$HOME/app-wt/"), add("$HOME/app/sub", NOW + 5)], repos],
    [[add("$HOME/link"), add("$HOME/tool"), add("$HOME/fork"), add("$HOME/mirror"), add("$HOME/web"), add("$HOME/unborn")], repos],
    [[add("$HOME/tool"), add("$HOME/app-wt"), add("$HOME/app", 1_700_000_100)], registered],
    [[add("$HOME/plain"), add("$HOME/missing"), add("relative"), add("$HOME/app/../plain")], repos],
    [[{op: "repo.add", params: {path: "$HOME/app", extra: 1}}, {op: "repo.add", params: {}}, {op: "repo.add", params: null}]],
    [[{op: "repo.add", params: {path: 1}}, {op: "repo.add", params: {path: ""}}, {op: "repo.add", params: {path: "/".repeat(4097)}}, {op: "repo.add", params: "x"}, {op: "repo.add", params: []}]],
  ];
  for (const [steps, setup] of cases) await compare(steps, setup);
}, 600_000);

// Registering a linked worktree rewrites both registry files; the reply resolves the main
// checkout through repo-paths.json, so seeded aliases of it pick the entry the reply names.
for (const transport of ["stdio", "http"] as const) {
  test.skipIf(!front)(`section 1a registries register a checkout over ${transport} like forced forwarding`, async () => {
    const cases: Case[] = rows(transport).map(row => ({name: row.name, seed: row.seed, steps: [{op: "repo.add", params: {path: "$H/added-wt"}, native: row.add, feed: row.feed}]}));
    const {out} = await differential(transport, cases, "repo.add");
    const outcome = (name: string) => out[cases.findIndex(c => c.name === name)]!;
    cases.forEach((c, i) => { if (c.steps[0]!.native) expect(out[i]!.reply, c.name).toContain('"key":"github.com/acme/'); });
    expect(outcome("top-level array registry and numeric aliases").reply).toContain('"key":"github.com/acme/b"');
    expect(outcome("__proto__ is an own key").reply).toContain('"key":"github.com/acme/b"');
    expect(outcome("alias values convert like property keys").reply).toContain('"key":"github.com/acme/b"');
    expect(outcome("a null alias falls back to the root").reply).toContain('"key":"github.com/acme/added"');
    expect(outcome("infinite lastUsed").files[0]).toStartWith('600 {"<home>/r/a":{"key":"github.com/acme/a","path":"<home>/r/a","lastUsed":null}');
    expect(outcome("integer index keys enumerate first").files[0]).toStartWith('600 {"2":');
  }, 180_000);
}

/** Native-only golden cases: registries that used to forward are registered by Rust (B8-4). */
test("native repo.add registers on registries that used to forward", () => {
  const home = mkdtempSync(join(tmpdir(), "native-ra-golden-"));
  repos(home);
  const state = join(home, "state");
  const run = (reposText?: string, aliasesText?: string) => {
    mkdirSync(state, {recursive: true});
    for (const [file, text] of [["repos.json", reposText], ["repo-paths.json", aliasesText]] as const) {
      if (text === undefined) continue;
      const path = join(state, file);
      rmSync(path, {force: true});
      writeFileSync(path, text);
    }
    const input = JSON.stringify({op: "repo.add", params: {path: join(home, "app")}, home, now: NOW}) + "\n";
    return JSON.parse(execFileSync(driver(), [], {input}).toString());
  };

  // A null entry is skipped; a string alias file is treated as {} and rewritten as an object.
  let out = run('{"/x":null}', '"abc"');
  expect(out).not.toHaveProperty("forwarded");
  expect(out.result.key).toBe("github.com/acme/app");
  // repo.add only rewrites the alias file for a linked checkout, so the string stays.
  expect(read(home, "state/repo-paths.json")).toBe('"abc"');

  // A lone surrogate in a string keeps its UTF-16 units on rewrite.
  const surrogate = '{"/a":{"key":"k\\ud800","path":"/a","lastUsed":1}}';
  out = run(surrogate);
  expect(out).not.toHaveProperty("forwarded");
  expect(read(home, "state/repos.json")).toContain("\\ud800");

  // Nesting past 128 reads as {} and is rewritten with only the new registration.
  const deep = `{"/a":{"key":"k","path":"/a","lastUsed":1,"d":${"[".repeat(129)}${"]".repeat(129)}}}`;
  out = run(deep);
  expect(out).not.toHaveProperty("forwarded");
  expect(read(home, "state/repos.json")).not.toContain('"d":');

  // A directory at either registry path is an internal write error.
  for (const name of ["repos.json", "repo-paths.json"]) {
    const path = join(state, name);
    rmSync(path, {recursive: true, force: true});
    mkdirSync(path, {recursive: true});
    expect(run().error).toEqual({code: "internal", message: "repository registry is not a file"});
  }
}, 180_000);

test("native project.strategy resolves absolute checkout paths like TypeScript", async () => {
  const get = (repo: string): Step => ({op: "project.strategy.get", params: {repo}});
  const cases: [Step[], Setup?][] = [
    [[get("$HOME/app/sub"), get("$HOME/app-wt"), get("$HOME/tool"), get("$HOME/plain"), get("$HOME/missing/x"), {op: "repo.list", params: {}}], repos],
    [[get("$HOME/tool"), get("$HOME/link")], registered],
    [[{op: "project.strategy.set", params: {repo: "$HOME/app-wt", executors: ["codex"], expect_rev: 0}}, get("$HOME/app"), {op: "project.strategy.list", params: {}}], repos],
    [[{op: "project.strategy.set", params: {repo: "$HOME/plain", executors: ["codex"], expect_rev: 0}}, {op: "project.strategy.set", params: {repo: "$HOME/tool", executors: ["unknown"], expect_rev: 0}}], repos],
    [[{op: "project.strategy.set", params: {repo: "$HOME/tool", executors: ["cursor"], expect_rev: 0}}, {op: "project.strategy.remove", params: {repo: "$HOME/tool", expect_rev: 1}}, {op: "project.strategy.remove", params: {repo: "$HOME/plain", expect_rev: 0}}], registered],
  ];
  for (const [steps, setup] of cases) await compare(steps, setup);
}, 600_000);
