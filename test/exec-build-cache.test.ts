import { expect, test } from "bun:test";
import { chmodSync, mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { buildCacheEnv, buildCacheNote, cargoConfigSetsWrapper, findOnPath } from "../src/exec/build-cache";
import { DEFAULT_LOCAL_MAX_TASKS, validateExecution } from "../src/config/execution";
import { planOwnedLaunch } from "../src/plugins/executor-launch-plan";
import { validateStrategy } from "../src/config/strategy";
import { createTask } from "../src/tasks/store";
import { fakeCtx, tmpDir } from "./helpers";

function binWith(...names: string[]): string {
  const bin = tmpDir();
  for (const name of names) { writeFileSync(join(bin, name), "#!/bin/sh\nexit 0\n"); chmodSync(join(bin, name), 0o755); }
  return bin;
}

test("findOnPath returns the first executable and skips relative entries, folders and non-executables", () => {
  const empty = tmpDir(), real = binWith("sccache"), plain = tmpDir();
  writeFileSync(join(plain, "sccache"), "not executable");
  mkdirSync(join(empty, "sccache"));
  expect(findOnPath("sccache", `relative:${empty}:${plain}:${real}`)).toBe(join(real, "sccache"));
  expect(findOnPath("sccache", `${empty}:${plain}`)).toBeNull();
  expect(findOnPath("sccache", undefined)).toBeNull();
});

test("buildCacheEnv points cargo at sccache unless it is off, missing or the user chose a wrapper", () => {
  const bin = binWith("sccache"), PATH = `${bin}:/usr/bin`;
  expect(buildCacheEnv({ PATH }, true)).toEqual({ RUSTC_WRAPPER: join(bin, "sccache") });
  expect(buildCacheNote(buildCacheEnv({ PATH }, true))).toContain("sccache");
  expect(buildCacheEnv({ PATH }, false)).toEqual({});
  expect(buildCacheEnv({ PATH: tmpDir() }, true)).toEqual({});
  expect(buildCacheEnv({ PATH, RUSTC_WRAPPER: "/opt/other" }, true)).toEqual({});
  expect(buildCacheEnv({ PATH, CARGO_BUILD_RUSTC_WRAPPER: "" }, true)).toEqual({});
  expect(buildCacheNote({})).toBe("");
});

test("execution: local tasks default to a cap, unlimited opts out, and the new keys are validated", () => {
  expect(DEFAULT_LOCAL_MAX_TASKS).toBe(3);
  expect(validateExecution(undefined).localMaxTasks).toBe(3);
  expect(validateExecution({}).localMaxTasks).toBe(3);
  expect(validateExecution({ local_max_tasks: null }).localMaxTasks).toBe(3);
  expect(validateExecution({ local_max_tasks: "unlimited" }).localMaxTasks).toBeNull();
  expect(validateExecution({ local_max_tasks: 5 }).localMaxTasks).toBe(5);
  expect(validateExecution({ build_cache: false, run_log_days: 0, run_log_max: 50 }))
    .toMatchObject({ buildCache: false, runLogDays: 0, runLogMax: 50 });
  expect(validateExecution({})).not.toHaveProperty("buildCache");
  expect(() => validateExecution({ build_cache: "yes" })).toThrow("execution.build_cache must be a boolean");
  expect(() => validateExecution({ run_log_days: -1 })).toThrow("execution.run_log_days must be an integer between 0 and 3650");
  expect(() => validateExecution({ run_log_max: 1.5 })).toThrow("execution.run_log_max must be an integer between 0 and 100000");
});

test("an owned launch carries RUSTC_WRAPPER only while execution.build_cache is on", async () => {
  const bin = binWith("opencode", "sccache");
  // A home without cargo configuration, so a wrapper in the developer's own ~/.cargo cannot interfere.
  const ctx = fakeCtx({ env: { PATH: `${bin}:${process.env.PATH}`, HOME: tmpDir() } });
  const task = createTask(ctx, { brief: { goal: "Do it", repo: tmpDir() }, kind: null, requestedExecutor: null, timeoutS: 30 });
  const s = validateStrategy({ planner: "claude-code", providers: { "claude-code": {}, codex: {} } }, "/x");
  const cfg = { ...s.providers.codex, via: "opencode" as const };
  const plan = (execution: unknown) => planOwnedLaunch(ctx, { cfg, task, execution: validateExecution(execution), placement: "current",
    workdir: task.brief.repo, dir: tmpDir(), brief: "test", repoRoots: [task.brief.repo] });
  const on = await plan(undefined), off = await plan({ build_cache: false });
  if ("refused" in on || "refused" in off) throw Error("launch refused");
  expect(on.env.RUSTC_WRAPPER).toBe(join(bin, "sccache"));
  // The task report stays free of it; only the environment changes.
  expect(on.note).not.toContain("build cache");
  expect(off.env.RUSTC_WRAPPER).toBeUndefined();
});

test("a rustc-wrapper in cargo configuration (repository, its parents or CARGO_HOME) is left alone", () => {
  const bin = binWith("sccache"), PATH = `${bin}:/usr/bin`, home = tmpDir(), repo = join(tmpDir(), "a", "repo");
  mkdirSync(repo, { recursive: true });
  expect(cargoConfigSetsWrapper({ HOME: home }, repo)).toBe(false);
  expect(buildCacheEnv({ PATH, HOME: home }, true, repo)).toEqual({ RUSTC_WRAPPER: join(bin, "sccache") });
  mkdirSync(join(home, ".cargo"));
  writeFileSync(join(home, ".cargo", "config.toml"), "[build]\nrustc-wrapper = \"/opt/other\"\n");
  expect(buildCacheEnv({ PATH, HOME: home }, true, repo)).toEqual({});
  const cargoHome = tmpDir();
  expect(cargoConfigSetsWrapper({ HOME: home, CARGO_HOME: cargoHome }, repo)).toBe(false);
  mkdirSync(join(repo, "..", ".cargo"));
  writeFileSync(join(repo, "..", ".cargo", "config"), "build.rustc-wrapper = \"x\"\n");
  expect(cargoConfigSetsWrapper({ CARGO_HOME: cargoHome }, repo)).toBe(true);
});
