import {afterAll, expect, test} from "bun:test";
import {execFileSync} from "node:child_process";
import {mkdtempSync, readdirSync, realpathSync, rmSync} from "node:fs";
import {tmpdir} from "node:os";
import {join} from "node:path";
import {callOp, parseOpParams} from "../src/api/ops";
import {handoverEffectsBridge} from "../src/api/handover-bridge";
import {onboardingEffectsBridge} from "../src/api/onboarding-bridge";
import {serviceEffectsBridge, updateEffectsBridge} from "../src/api/install-apply-bridge";
import {toApiError} from "../src/api/errors";
import {fakeCtx} from "./helpers";
import {closedPort, pinnedEnv} from "./isolated-port";

const CLOSED = String(closedPort());
/** The process env of every child, and the base env both sides see, never fall back to the real service port. */
const CHILD_ENV = pinnedEnv({...process.env, PACER_PORT: CLOSED});
const BASE_ENV = {PATH: "/usr/bin:/bin", PACER_PORT: CLOSED};

let binary: string;
function driver() {
  if (!binary) {
    execFileSync("cargo", ["build", "-q", "-p", "pacer-server", "--example", "config_ops_diff", "--locked"], {env: CHILD_ENV});
    const metadata = JSON.parse(execFileSync("cargo", ["metadata", "--no-deps", "--format-version", "1", "--locked"], {env: CHILD_ENV}).toString());
    binary = join(metadata.target_directory, "debug/examples/config_ops_diff");
  }
  return binary;
}
const NOW = 1_700_000_000.5;
const homes: string[] = [];
afterAll(() => { for (const home of homes) rmSync(home, {recursive: true, force: true}); });
const home = () => { const dir = realpathSync(mkdtempSync(join(tmpdir(), "native-install-apply-"))); homes.push(dir); return dir; };

type Op = "service.install" | "update.apply" | "service.handover" | "service.work" | "onboarding.try";
type Step = {op: Op; params: unknown; env?: Record<string, string>};
const EFFECT = {installed: true, running: true, restarting: true};

/** The single Core effect an accepted native op requests, mirroring the Rust bridge call. */
function expectedEffect(step: Step): unknown {
  switch (step.op) {
    case "service.install": return {kind: "install"};
    case "update.apply": return {kind: "apply"};
    case "onboarding.try": return {kind: "onboarding-try"};
    // Native since S4.10: answered without a Core effect (see `nativeReply`).
    case "service.work": case "service.handover": return undefined;
  }
}

/** What a native-only op answers in an empty home: nothing runs, nothing hands over. */
function nativeReply(step: Step, reply: Record<string, unknown>): void {
  const result = reply.result as Record<string, unknown>;
  expect(typeof result.pacer).toBe("string");
  if (step.op === "service.work") {
    expect(result).toEqual({pacer: result.pacer, tasks: [], sessions: [],
      counts: {tasks: 0, sessions: 0, older_runners: 0, older_sessions: 0, reopen_to_update: 0}});
  } else {
    expect(result).toEqual({pacer: result.pacer, tasks: 0, sessions: 0, handed_over: 0, kept_on_previous_runner: 0,
      summary: `Updated to v${result.pacer}. 0 tasks and 0 sessions kept running; 0 stayed on the previous runner.`});
  }
}

/** Native answers each step through a recording Core bridge that replies with `EFFECT`. */
function native(steps: Step[], dir: string): Array<Record<string, unknown>> {
  const input = steps.map(step => JSON.stringify({op: step.op, params: step.params, home: dir, now: NOW, env: {...BASE_ENV, ...step.env}, effectResult: EFFECT})).join("\n") + "\n";
  return execFileSync(driver(), {input, env: CHILD_ENV}).toString().trim().split("\n").map(line => JSON.parse(line));
}

/**
 * TypeScript's `parseOpParams` (the caller refusals and the schema, never the handler) is the reference: a refused
 * request must fail natively with the same error and no Core effect; an accepted one must request exactly one effect.
 * Neither side runs a service manager or an update.
 */
function compare(steps: Step[]) {
  const ts = home(), rs = home();
  const actual = native(steps, rs);
  steps.forEach((step, i) => {
    const label = JSON.stringify(step);
    const ctx = fakeCtx({pacerHome: ts, home: ts, now: NOW, env: {...BASE_ENV, ...step.env}});
    const {effects, ...reply} = actual[i];
    let refusal: unknown;
    try { parseOpParams(ctx, step.op, step.params); } catch (error) { refusal = toApiError(error); }
    if (refusal) {
      expect(reply, label).toEqual({error: refusal});
      expect(effects, label).toEqual([]);
    } else if (expectedEffect(step) === undefined) {
      nativeReply(step, reply);
      expect(effects, label).toEqual([]);
    } else {
      expect(reply, label).toEqual({result: EFFECT});
      expect(effects, label).toEqual([expectedEffect(step)]);
    }
  });
  expect(readdirSync(rs)).toEqual([]);
}

test("native service.install refuses and validates like TypeScript and hands consent to Core", () => {
  const install = (params: unknown, env?: Record<string, string>): Step => ({op: "service.install", params, env});
  compare([
    install({consent: true}), install({consent: true, extra: 1}),
    install({}), install(null), install({consent: false}), install({consent: "true"}), install({consent: 1}),
    install([]), install("x"), install(1), install(false),
    install({consent: true}, {PACER_ROLE: "executor"}), install([], {PACER_ROLE: "executor", PACER_ENFORCEMENT_TOKEN: "t"}),
    install({consent: true}, {PACER_ENFORCEMENT_TOKEN: "t"}), install({}, {PACER_ENFORCEMENT_TOKEN: "t"}),
    install({consent: true}, {PACER_ROLE: "planner", PACER_ENFORCEMENT_TOKEN: ""}),
  ]);
}, 600_000);

test("native update.apply refuses and validates like TypeScript and hands the job to Core", () => {
  const apply = (params: unknown, env?: Record<string, string>): Step => ({op: "update.apply", params, env});
  compare([
    apply({}), apply(null), apply({force: true}),
    apply([]), apply("x"), apply(0), apply(false),
    apply({}, {PACER_ROLE: "executor"}), apply(1, {PACER_ROLE: "executor", PACER_ENFORCEMENT_TOKEN: "t"}),
    apply({}, {PACER_ENFORCEMENT_TOKEN: "t"}), apply([], {PACER_ENFORCEMENT_TOKEN: "t"}),
  ]);
}, 600_000);

test("native service.handover refuses and validates like TypeScript and answers natively with nothing handed over", () => {
  const handover = (params: unknown, env?: Record<string, string>): Step => ({op: "service.handover", params, env});
  compare([
    handover({}), handover({wait_s: 0}), handover({wait_s: 60}), handover({wait_s: 5, extra: 1}),
    handover(null), handover({wait_s: "5"}), handover({wait_s: 1.5}), handover({wait_s: -1}), handover({wait_s: 61}),
    handover([]), handover("x"), handover(1), handover(false),
    // `service.handover` is an upgrade op: executors are refused like install and apply.
    handover({}, {PACER_ROLE: "executor"}),
    handover({}, {PACER_ROLE: "executor", PACER_ENFORCEMENT_TOKEN: "t"}),
    handover({}, {PACER_ENFORCEMENT_TOKEN: "t"}),
  ]);
}, 600_000);

test("native service.work refuses and validates like TypeScript and answers natively", () => {
  const work = (params: unknown, env?: Record<string, string>): Step => ({op: "service.work", params, env});
  compare([
    work({}), work(null),
    work([]), work("x"), work(0), work(false),
    // `service.work` is not an upgrade op: executors pass through.
    work({}, {PACER_ROLE: "executor"}),
    work({}, {PACER_ENFORCEMENT_TOKEN: "t"}),
  ]);
}, 600_000);

test("native onboarding.try validates like TypeScript and hands the delegation to Core", () => {
  const try_ = (params: unknown, env?: Record<string, string>): Step => ({op: "onboarding.try", params, env});
  compare([
    try_({}), try_(null), try_({extra: 1}),
    try_([]), try_("x"), try_(0), try_(false),
    // Enforcement identity is refused like parseOpParams; executors are refused by the handler (see below).
    try_({}, {PACER_ENFORCEMENT_TOKEN: "t"}),
  ]);
}, 600_000);

test("native onboarding.try refuses executor sessions like the Core handler", () => {
  // `parseOpParams` accepts executors (onboarding.try is not an upgrade op); the refusal comes from
  // `tryDelegation`'s `isExecutorSession` check. Rust answers it natively with no Core effect.
  const step: Step = {op: "onboarding.try", params: {}, env: {PACER_ROLE: "executor"}};
  const dir = home();
  const [reply] = native([step], dir);
  expect(reply).toMatchObject({
    error: {
      code: "not_allowed",
      message: "PACER_ROLE=executor: pacer executors cannot delegate onward; complete the assigned task directly.",
    },
  });
  expect(reply.effects).toEqual([]);
  expect(readdirSync(dir)).toEqual([]);
}, 600_000);

test("work-grant callers stay on the TypeScript path", () => {
  const steps: Step[] = [
    {op: "service.install", params: {consent: true}, env: {PACER_WORK_GRANT: "pwg_x"}},
    {op: "update.apply", params: {}, env: {PACER_WORK_GRANT: "pwg_x"}},
    {op: "service.handover", params: {wait_s: 0}, env: {PACER_WORK_GRANT: "pwg_x"}},
    {op: "service.work", params: {}, env: {PACER_WORK_GRANT: "pwg_x"}},
  ];
  expect(native(steps, home())).toEqual([{forwarded: true}, {forwarded: true}, {forwarded: true}, {forwarded: true}]);
}, 600_000);

test("the Core effects bridge runs only the effect it names", async () => {
  const ctx = fakeCtx({pacerHome: home(), now: NOW});
  for (const request of [undefined, null, [], {}, {kind: "apply"}, {kind: "install "}]) {
    await expect(serviceEffectsBridge(ctx, request)).rejects.toMatchObject({code: "invalid_input", message: "service effect required"});
  }
  for (const request of [undefined, {}, {kind: "install"}]) {
    await expect(updateEffectsBridge(ctx, request)).rejects.toMatchObject({code: "invalid_input", message: "update effect required"});
  }
});

test("the update effect runs the reference update.apply preflight", async () => {
  // A non-standalone core is refused before any download, so neither run touches a release or a binary.
  const deps = {update: {standalone: false}};
  const reply = async (run: () => Promise<unknown>) => { try { return {result: await run()}; } catch (error) { return {error: toApiError(error)}; } };
  const dir = home();
  const ctx = fakeCtx({pacerHome: dir, home: dir, now: NOW});
  const viaBridge = await reply(() => updateEffectsBridge(ctx, {kind: "apply"}, deps));
  expect(viaBridge).toEqual(await reply(() => callOp(ctx, "update.apply", {}, deps)));
  expect(viaBridge).toMatchObject({error: {code: "not_allowed"}});
});

test("the handover effects bridge runs only the effect it names", async () => {
  const ctx = fakeCtx({pacerHome: home(), now: NOW});
  for (const request of [undefined, null, [], {}, {kind: "apply"}, {kind: "work "}, {kind: "handover "}]) {
    await expect(handoverEffectsBridge(ctx, request)).rejects.toMatchObject({code: "invalid_input", message: "handover effect required"});
  }
});

test("the onboarding effects bridge runs only the effect it names", async () => {
  const ctx = fakeCtx({pacerHome: home(), now: NOW});
  for (const request of [undefined, null, [], {}, {kind: "handover"}, {kind: "onboarding-try "}]) {
    await expect(onboardingEffectsBridge(ctx, request)).rejects.toMatchObject({code: "invalid_input", message: "onboarding effect required"});
  }
});
