import { runnerEnv } from "../exec/launch";
import { isCursorFamily, resolveBuildCli } from "../exec/cursor-cli";
import { join } from "node:path";
import { resolveRunner } from "../config/runner-id";
import { loadStrategy } from "../config/strategy";
import { runTestTask } from "../endpoints/test-task";
import { readEndpointState, redactEndpointError, writeEndpointState } from "../endpoints/state";
import { readJson, writeJsonAtomic } from "../fsutil";
import { detectAgents, AGENT_BINS } from "../install/detection";
import type { AgentId } from "../install/detection";
import { startJob, type Job } from "../jobs/registry";
import type { Ctx } from "../types";
import { accountSignIn } from "../usage/signin";
import { readAccountUsage } from "../usage";
import { accountEvidenceScope } from "../evidence/scope";
import { list as listAccounts } from "./accounts";
import { CoreError } from "./errors";
import { check as checkLimits, type LimitsRow } from "./limits";
import { withLock } from "./lock";
import { availableModels, closestModels, isOffered } from "../models/available";

export interface RunnerCheck { at: number; passed: boolean; detail: string }
export interface RunnerCheckDeps {
  detectAgents?: typeof detectAgents;
  listAccounts?: (ctx: Ctx) => Promise<{name: string; signedIn: boolean | null}[]>;
  checkLimits?: typeof checkLimits;
  availableModels?: typeof availableModels;
  runTestTask?: typeof runTestTask;
}
const file = (ctx: Ctx) => join(ctx.pacerHome, "state", "runner-checks.json");
export function readRunnerCheck(ctx: Ctx, id: string): RunnerCheck | null {
  return readJson<Record<string, RunnerCheck>>(file(ctx))?.[id] ?? null;
}
function usageDetail(row: LimitsRow | undefined, usage: string): string {
  if (usage === "unmetered") return "unmetered";
  if (row?.usedPct == null) return "no limit reported";
  const window = row.window ?? "usage";
  return `${window[0].toUpperCase()}${window.slice(1)} window · ${row.usedPct}% used`;
}

export async function checkRunner(ctx: Ctx, id: string, deps: RunnerCheckDeps = {}): Promise<Job> {
  const strategy = loadStrategy(ctx), runner = resolveRunner(strategy, id);
  if (!runner) throw new CoreError("unknown_executor", `unknown runner ${id}`);
  const account = strategy.accounts[runner.account];
  return startJob(ctx, "runner.check", runner.id, ["CLI found", "Signed in", "Usage readable", "Model offered", "Test task"], async step => {
    let current = "CLI found";
    const perform = async (name: string, detail: string, run: () => Promise<void>) => {
      current = name; step.start(name, detail);
      await run(); step.pass(name, detail);
    };
    let detail = "Executor is ready";
    let passed = false;
    // The account-level endpoint state (endpoints/state.json) records the test of the runner `account.test` uses:
    // the account's local OpenCode runner (strategy validation allows remote runners only for Codex and Claude Code).
    const ownsEndpointState = (account.source === "opencode" || !!account.connection) && runner.agent === "opencode" && !runner.host;
    try {
      let grokStatus: Awaited<ReturnType<typeof resolveBuildCli>> | undefined;
      const names = {agy: "Antigravity", codex: "Codex", "claude-code": "Claude Code", cursor: "Cursor", grok:"Grok Build", opencode: "OpenCode"};
      await perform("CLI found", `${names[runner.agent]} on ${runner.host ?? "this Mac"}`, async () => {
        if (!runner.host && isCursorFamily(runner.agent)) {
          const identity = await resolveBuildCli(ctx,undefined,
            {...ctx.env,...await runnerEnv(ctx,runner,true)},runner.agent,false,true);
          if (identity.kind === "grok") grokStatus = identity;
          else if (identity.reason) throw Error(identity.reason);
          return;
        }
        const agent = runner.agent in AGENT_BINS ? runner.agent as AgentId : undefined;
        const found = (await (deps.detectAgents ?? detectAgents)(ctx, {host: runner.host ?? undefined, agent})).find(a => a.agent === runner.agent);
        if (!found?.found) throw Error(found?.install_hint ?? "Agent CLI not found");
      });
      // Reactive and unmetered accounts have no usage reader to authenticate.
      const hasUsage = account.usage === "quota" || account.usage === "metered";
      // Sign-in is the shared local login state (login indicator plus recorded
      // authentication failures), never a usage reading. A remote runner's login
      // lives on its host, where the test task exercises it.
      const local = runner.host === null;
      await perform("Signed in", local ? `Account ${account.name}` : `Account ${account.name} · checked by the test task on ${runner.host}`, async () => {
        if (!local) return;
        if (grokStatus) {
          if (grokStatus.reason) throw Error(grokStatus.reason);
          return;
        }
        const status = (await (deps.listAccounts ?? listAccounts)(ctx)).find(a => a.name === account.name);
        if (!status) throw Error(`Sign in to account ${account.name}`);
        if (status.signedIn === false) {
          const signIn = accountSignIn(ctx, account, accountEvidenceScope(account, strategy.hosts));
          throw Error(`Sign in to account ${account.name}${signIn.reason ? ` (${signIn.reason})` : ""}`);
        }
      });
      let row = (await (deps.checkLimits ?? checkLimits)(ctx, strategy)).find(r => r.account === account.name);
      const collectUsage = local && account.kind === "claude" && account.usage === "quota"
        && (row?.usedPct == null || row.stale);
      // Native usage first appears after the agent runs with this account (the Claude
      // Code status line or Codex session logs). Routing treats it as unknown, so a
      // missing first reading is skipped with its hint instead of failing the check.
      const native = account.kind === "claude" || account.kind === "codex";
      if (collectUsage) {
        step.start("Usage readable", "Collecting account usage from the test task");
      } else if (native && row && row.capturedAt === null && row.usedPct === null) {
        step.start("Usage readable");
        step.skip("Usage readable", `No usage reading yet${row.error ? ` · ${row.error}` : ""}${row.hint ? ` · ${row.hint}` : ""}`);
      } else {
        await perform("Usage readable", usageDetail(row, account.usage), async () => {
          if (row?.error) throw Error(row.error);
          if (hasUsage && !row) throw Error("Usage reading unavailable");
        });
      }
      // The provider must still offer the runner's model; only a missing
      // listing (agent default or unknown) keeps the check from judging it.
      current = "Model offered";
      const listing = await (deps.availableModels ?? availableModels)(ctx, runner.id);
      step.start("Model offered");
      if (listing.source === "none") {
        step.skip("Model offered", "No model list for this agent");
      } else if (!runner.model) {
        step.skip("Model offered", "Uses the agent's default model");
      } else if (listing.models === null || !listing.models.length) {
        // An empty listing is unknown (sign-in dropped, provider renamed), never "no models".
        step.skip("Model offered", `Could not check: ${listing.note ?? "unknown"}`);
      } else {
        const closest = closestModels(listing, runner.model);
        if (!isOffered(listing, runner.model)) {
          throw Error(`${runner.model} is no longer offered by ${account.provider ?? account.name}${closest.length ? `; try ${closest[0]}` : ""}`);
        }
        step.pass("Model offered", `${runner.model} is offered`);
      }
      await perform("Test task", "Write and run a one-line test in a scratch worktree", () => (deps.runTestTask ?? runTestTask)(ctx, runner.id));
      if (ownsEndpointState) writeEndpointState(ctx, account.name, { state: "ready", checked_at: new Date(ctx.now * 1000).toISOString() });
      if (collectUsage) {
        // The initial account listing cached the empty reading. Bypass that cache
        // before checking the telemetry just emitted by this account's test task.
        current = "Usage readable";
        step.start(current, "Verifying account usage collected by the test task");
        await readAccountUsage(ctx, account, Object.values(strategy.runners).filter(r => r.account === account.name), true, false, strategy.hosts);
        row = (await (deps.checkLimits ?? checkLimits)(ctx, strategy)).find(r => r.account === account.name);
        await perform("Usage readable", usageDetail(row, account.usage), async () => {
          if (row?.usedPct == null || row.stale || row.error) {
            throw Error("Claude Code did not report current account usage after the test task. Update Claude Code and check that this account has a Pro or Max subscription.");
          }
        });
      }
      passed = true;
    } catch (error) {
      const secrets = Object.entries(ctx.env).filter(([key]) => /key|token|secret|password/i.test(key)).map(([,value]) => value ?? "");
      detail = redactEndpointError(error instanceof Error ? error.message : String(error), secrets);
      // A missing key is the more useful reason and stays until the key is back.
      if (ownsEndpointState && current === "Test task" && readEndpointState(ctx, account.name).state !== "key_missing") {
        try { writeEndpointState(ctx, account.name, { state: "not_working", detail }); } catch { /* keep the check's own failure */ }
      }
      step.fail(current, detail);
      throw new Error(detail);
    } finally {
      await withLock(ctx, "runner-checks", async () => {
        const results = readJson<Record<string, RunnerCheck>>(file(ctx)) ?? {};
        results[runner.id] = {at: ctx.now, passed, detail};
        writeJsonAtomic(file(ctx), results);
      });
    }
  });
}
