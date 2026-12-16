#!/usr/bin/env bun
import { apiCommand } from "./commands/api";
import { coreBuildDescriptor } from "./update/desktop/build-identity";
import { askCommand } from "./commands/ask";
import { compiledNativeFixture, compiledNativeFixtureSha256 } from "./update/desktop/native-fixture";
import { DESKTOP_IDENTIFIERS } from "./update/desktop/bundle-identity";
import { compiledAppleTeamId, compiledSignerPins, compiledSigningCertSha1 } from "./update/desktop/native-os";
import { consumeNativePairedBootstrap, configuredPairedNativeBootstrap } from "./update/desktop/native-paired-bootstrap";
import { signerKind } from "./update/desktop/signer-requirement";
import { currentVersion } from "./update/version";
import { settleLiveReleases } from "./tasks/api";
import { uninstallAll } from "./install/uninstall-all";
import { callOp } from "./api/ops";
import { reportCommand } from "./session/reports";
import { openSession, sessionInfo } from "./session/service";
import { handBackTask, takeoverTask } from "./session/takeover";
import { attachDirectory, attachSession } from "./session/attach";
import { createInterface } from "node:readline/promises";
import { runDashboard } from "./dashboard/cli";
import { setupCmd, SETUP_USAGE } from "./commands/setup";
import * as core from "./core";
import { CoreError } from "./core/errors";
import { isExecutorSession } from "./install/role";
import { verifiedStepWorker } from "./workflow/step-identity";
import { callerRunParticipant } from "./workflow/run-grant";
import { pruneUndoSnapshotsAtStartup } from "./install/undo-store";
import { EXTRA_COMMANDS, findCommand } from "./commands/index";
import type { Result } from "./commands/types";
import { GUARD_PLANNERS } from "./guard/guard";
import { MissingStrategyError, PLANNERS, StrategyError } from "./config/strategy";
import { makeCtx } from "./ctx";
import { runMcpStdio } from "./mcp/server";
import { markServeRegistry, shutdownPlugins } from "./plugins";
import { holdOwnerKey } from "./plugins/host-bridge";
import { CORE_SECRETS_ENV, CORE_SECRETS_STDIN, LEGACY_CORE_SECRETS, legacyCoreSecrets, readCoreSecrets, scrubCoreSecrets, type CoreSecrets } from "./core-secrets";
import { runStdio } from "./api/stdio";
import { StringDecoder } from "node:string_decoder";
import { DEFAULT_PORT, startServer } from "./serve/http";
import { DelegateError, type SpawnRunner, spawnRunner } from "./tasks/api";
import { runTask } from "./tasks/runner";
import { terminalEnv } from "./exec/login-env";
import type { Ctx } from "./types";
import { ensureIdentity } from "./identity/store";

/** Test seam: how the CLI starts a task runner. Tests swap it so they never spawn `pacer _run`.
 *  `runTask` lets a test exercise the real `_run` allow-list hop without launching a planner. */
export const cliDeps: { spawnRunner: SpawnRunner; runTask?: typeof runTask } = { spawnRunner };

const USAGE = `usage: pacer <command>
  dashboard                                      live interactive terminal dashboard
  report --task <task-id> --outcome done|failed|needs-input|running --summary <text>
  takeover <task-id> [--no-attach]
  attach <task-id> [--read-only] [--control] [--force] [--replay] [--attempt <n>] [--open [terminal|tmux|orca]]
  ask "<question>" [--scope ..] [--json]       ask the assistant (executors: record one question and stop the task)
  host list [--json] | check <alias> [--repo <path>] [--json] | setup <alias> [--repo <path>] | clean <alias> [--json]
  mcp [--assistant]                               run the MCP server on stdio; --assistant serves only the assistant's tools for one turn
  api list|describe <op>|call <op> [--json]       discover and invoke protocol v3 operations
  api --stdio                                    JSON-RPC (send hello with protocol 3 first)
  serve [--port <n>] [--internal]                local HTTP status endpoint (default ${DEFAULT_PORT})
  ${SETUP_USAGE}                connect detected agent CLIs
  help                                           this message
install <planner> [--mcp|--no-mcp]: skill and hooks; MCP is optional.
update refreshes installed skills, policy and hooks; --no-reinstall skips refresh.
Cursor and OpenCode also read ~/.claude/skills; Cursor also reads ~/.codex/skills.
Identical pacer skill copies may appear; update refresh keeps them identical.`;

function help(): string {
  const builtins = new Set(["host", "mcp", "api", "serve", "help", "--help", "-h", "_run"]);
  const extras = EXTRA_COMMANDS.filter((c) => !builtins.has(c.name));
  return extras.length ? `${USAGE}\n${extras.map((c) => `  ${c.usage}`).join("\n")}` : USAGE;
}

function explain(e: unknown): string {
  if (e instanceof MissingStrategyError) {
    return `pacer: no strategy at ${e.path}. Run: pacer init`;
  }
  if (e instanceof StrategyError || e instanceof DelegateError || e instanceof CoreError) return `pacer: ${e.message}`;
  return `pacer: ${(e as Error).message ?? String(e)}`;
}

/** --key value pairs; names in `booleans` take no value. */
function parseFlags(args: string[], booleans: string[]): { opts: Record<string, string | true>; pos: string[] } {
  const opts: Record<string, string | true> = {};
  const pos: string[] = [];
  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (!a.startsWith("--")) {
      pos.push(a);
      continue;
    }
    const key = a.slice(2);
    if (booleans.includes(key) || i + 1 >= args.length) opts[key] = true;
    else opts[key] = args[++i];
  }
  return { opts, pos };
}

const str = (v: string | true | undefined): string | undefined => (typeof v === "string" ? v : undefined);
const fresh = (ctx: Ctx): Ctx => ({ ...ctx, now: Date.now() / 1000 });

const QUESTION_BLOCKS: readonly string[] = ["step", "branch", "nothing"];

/** `pacer ask` with any structured flag goes to `question.ask`. */
function isStructuredAsk(args: string[]): boolean {
  return args.some(a => ["--type", "--option", "--recommend", "--blocks", "--artifact", "--step", "--attempt"]
    .some(flag => a === flag || a.startsWith(`${flag}=`)));
}

/**
 * Only `report` still enters the TypeScript CLI as attempt plumbing (`reportDestination`), since `_session` and
 * `_session-hook` run natively in `pacer-session-host`.
 */
function isAttemptPlumbing(cmd: string, _args: string[], ctx: Ctx): boolean {
  return cmd === "report" && !!ctx.env.PACER_RUN_DIR && !!ctx.env.PACER_REPORT_TOKEN;
}

/**
 * The exact planner hook commands `pacer install` writes into an agent's user settings that read or change the
 * user's own planner session: its messages, budget status and rate limits. Under a grant they succeed with no
 * output and dispatch nothing; a refusal (exit 2) would block the agent's prompts, stops and tools.
 */
function isUserPlannerHook(cmd: string, args: string[]): boolean {
  if (cmd === "statusline") return args.length === 0;
  if (cmd === "status") return args.length === 2 && args[0] === "--hook" && (PLANNERS as readonly string[]).includes(args[1]!);
  return cmd === "msg" && args.length === 4 && args[0] === "hook" && ["session", "stop", "prompt"].includes(args[1]!) &&
    args[2] === "--planner" && ["claude-code", "codex"].includes(args[3]!);
}

/**
 * The installed guard hook keeps its policy under a grant, so it reaches `runGuard`. Strict enforcement is not
 * widened: only a strict executor with its enforcement token passes, on the work-grant gate's own condition.
 */
function isPlannerGuard(cmd: string, args: string[], ctx: Ctx): boolean {
  return cmd === "guard" && args.length === 2 && args[0] === "--planner" &&
    (GUARD_PLANNERS as readonly string[]).includes(args[1]!) && ctx.env.PACER_ENFORCEMENT_MODE !== "strict";
}

/** The commands a workflow step worker may run under its work grant: its own step's reports. */
function isStepReport(cmd: string, args: string[]): boolean {
  return cmd === "step" && (args[0] === "result" || args[0] === "artifact") || cmd === "ask" && isStructuredAsk(args);
}

/**
 * Read-only run and workflow commands a resolved participant may run under its
 * work grant. Writes stay on the scoped-dispatch refusal below.
 */
function isParticipantRead(cmd: string, args: string[], ctx: Ctx): boolean {
  if (!callerRunParticipant(ctx)) return false;
  const sub = args.find(arg => !arg.startsWith("-"));
  if (cmd === "run") return sub === "show" || sub === "list";
  if (cmd === "workflow") return sub === "list" || sub === "validate";
  return false;
}

 export async function main(argv: string[], ctx: Ctx = makeCtx()): Promise<Result> {
  // Only this Core may hold its secrets: no environment it passes on carries them.
  let secretsOnStdin: boolean;
  let secrets: CoreSecrets = {};
  let nativeBootstrap;
  const legacySecrets = legacyCoreSecrets(ctx.env);
  try {
    secretsOnStdin = scrubCoreSecrets(ctx.env);
    nativeBootstrap = consumeNativePairedBootstrap(ctx.env);
    if (nativeBootstrap && !(argv[0] === "serve" && argv.includes("--internal"))) {
      return {code:2,out:"",err:"Native bootstrap requires the internal service"};
    }
    // A paired native Core authenticates its parent channel before it reads a byte from it.
    if (secretsOnStdin && !nativeBootstrap) secrets = readCoreSecrets();
  } catch (error) { return {code:2,out:"",err:explain(error)}; }
  if (secrets.ownerKey) holdOwnerKey(secrets.ownerKey);
  const [cmd = "status", ...rest] = argv;
  const orchestrator = ctx.env.PACER_ROLE === "orchestrator" || !!ctx.env.PACER_RUN_GRANT;
  if ((orchestrator || ctx.env.PACER_WORK_GRANT) && !ctx.env.PACER_ASSISTANT_GRANT && isUserPlannerHook(cmd, rest))
    return {code:0,out:"",err:""};
  const exempt = isAttemptPlumbing(cmd, rest, ctx) || isPlannerGuard(cmd, rest, ctx);
  if (ctx.env.PACER_WORK_GRANT && !exempt && !["dispatch", "mcp", "api", "review", "x"].includes(cmd)
    && !(cmd === "guard" && ctx.env.PACER_ENFORCEMENT_MODE === "strict" && !!ctx.env.PACER_ENFORCEMENT_TOKEN)
    && !(isStepReport(cmd, rest) && verifiedStepWorker(ctx))
    && !isParticipantRead(cmd, rest, ctx))
    return {code:2,out:"",err:"pacer: work grants only allow scoped dispatch commands"};
  if (ctx.env.PACER_ASSISTANT_GRANT && cmd !== "mcp")
    return {code:2,out:"",err:"pacer: an assistant grant only allows the MCP server"};
  // Orchestrator turns: review/stop/step result|skip|retry|artifact / run decide|choose|submit-graph|sync|publish,
  // plus run show|list and workflow list|validate (reads may cross runs). Never delegate or run.answer.
  // run.cleanup stays person-only (refused here and in the op).
  if (!exempt && orchestrator) {
    const sub = rest[0];
    // Flags may precede the subcommand (`run --json show`). Reads are the
    // participant route; the grant still refuses a write outside its own run.
    const readSub = rest.find(arg => !arg.startsWith("-"));
    const allowed =
      cmd === "review" || cmd === "stop"
      || (cmd === "step" && (sub === "result" || sub === "skip" || sub === "retry" || sub === "artifact"))
      || (cmd === "run" && (sub === "decide" || sub === "choose" || sub === "submit-graph" || sub === "sync" || sub === "publish"))
      || (cmd === "run" && (readSub === "show" || readSub === "list"))
      || (cmd === "workflow" && (readSub === "list" || readSub === "validate"))
      || cmd === "answer" || cmd === "question" || cmd === "ask"
      || cmd === "api" || cmd === "mcp";
    if (!allowed) {
      return {
        code: 2, out: "",
        err: "pacer: orchestrator role only allows review, stop, step result|skip|retry|artifact, run decide|choose|submit-graph|sync|publish|show|list, workflow list|validate, answer, question, ask --type ...",
      };
    }
  }
  if (cmd === "--pacer-fixture-startup-cleanup" && compiledNativeFixture()) {
    if (rest.length) return {code:2,out:"",err:"Fixture cleanup accepts no arguments"};
    try {
      const {reserveFixtureStartupCleanup}=await import("./update/desktop/native-fixture-cleanup");
      return {code:0,out:JSON.stringify(await reserveFixtureStartupCleanup()),err:""};
    } catch { return {code:2,out:"",err:"Fixture startup cleanup proof is unavailable"}; }
  }
  if (cmd === "--pacer-native-transport-test") {
    if (rest.length) return {code:2,out:"",err:"Native transport smoke accepts no arguments"};
    try {
      const {nativeTransportSelfTest}=await import("./update/desktop/native-transport-test");
      return {code:0,out:JSON.stringify(await nativeTransportSelfTest()),err:""};
    } catch { return {code:2,out:"",err:"Verified native transport unavailable"}; }
  }
  switch (cmd) {
    case "--pacer-component-descriptor": {
      if (rest.length) return {code:2,out:"",err:"usage: pacer --pacer-component-descriptor"};
      return {code:0,err:"",out:JSON.stringify(coreBuildDescriptor())};
    }
    case "--pacer-identity": {
      if (rest.length) return {code:2,out:"",err:"usage: pacer --pacer-identity"};
      const appleTeamId=compiledAppleTeamId(), signingCertSha1=compiledSigningCertSha1(), pins=compiledSignerPins();
      return {code:0,err:"",out:JSON.stringify({schema:1,role:"cli",bundleId:DESKTOP_IDENTIFIERS.cli,version:currentVersion(),arch:process.arch==="arm64"?"aarch64":process.arch==="x64"?"x86_64":process.arch,fixture:!!compiledNativeFixture(),otaMode:compiledNativeFixture()?"fixture":pins?"production":"disabled",appleTeamId,signingCertSha1,signer:pins?signerKind(pins):null,fixturePolicySha256:compiledNativeFixtureSha256()})};
    }
    case "uninstall":
      return rest.includes("--all") ? uninstallAll(rest, ctx) : findCommand(cmd)!.run(rest, ctx);
    case "dashboard": return runDashboard(rest, ctx);
    case "setup": return setupCmd(rest, ctx);
    case "ask": {
      // Structured flags → question.ask; executors without flags use task.ask; else assistant.
      if (isStructuredAsk(rest)) {
        try {
          const options: { value: string }[] = [];
          let type: string | undefined, recommend: string | undefined, blocks = "step", text: string | undefined;
          let artifact: string | undefined, stepId: string | undefined, attempt: number | undefined;
          for (let i = 0; i < rest.length; i++) {
            const a = rest[i]!;
            if (a === "--type" || a.startsWith("--type=")) type = a.includes("=") ? a.slice(7) : rest[++i];
            else if (a === "--option" || a.startsWith("--option=")) {
              const v = a.includes("=") ? a.slice(9) : rest[++i];
              if (v) options.push({ value: v });
            } else if (a === "--recommend" || a.startsWith("--recommend=")) {
              recommend = a.includes("=") ? a.slice(12) : rest[++i];
            } else if (a.startsWith("--blocks=")) blocks = a.slice(9);
            else if (a === "--blocks") {
              // The prompts show a bare `--blocks`: it means "step" unless a value follows.
              blocks = QUESTION_BLOCKS.includes(rest[i + 1] ?? "") ? rest[++i]! : "step";
            } else if (a === "--artifact" || a.startsWith("--artifact=")) {
              artifact = a.includes("=") ? a.slice(11) : rest[++i];
            } else if (a === "--step" || a.startsWith("--step=")) {
              stepId = a.includes("=") ? a.slice(7) : rest[++i];
            } else if (a === "--attempt" || a.startsWith("--attempt=")) {
              const raw = a.includes("=") ? a.slice(10) : rest[++i];
              attempt = Number(raw);
              if (!Number.isInteger(attempt) || attempt < 1) {
                throw new Error('usage: pacer ask --type <kind> [--option ...] [--recommend] [--blocks] [--artifact] [--step] [--attempt] "<text>"');
              }
            } else if (a.startsWith("--")) throw new Error(`unknown option ${a}`);
            else if (text === undefined) text = a;
            else throw new Error('usage: pacer ask --type <kind> [--option ...] [--recommend] [--blocks] [--artifact] [--step] [--attempt] "<text>"');
          }
          if (!type || !text?.trim()) {
            throw new Error('usage: pacer ask --type <kind> [--option ...] [--recommend] [--blocks] [--artifact] [--step] [--attempt] "<text>"');
          }
          const result = await callOp(ctx, "question.ask", {
            text,
            answerType: type,
            blocks,
            ...(options.length ? { options } : {}),
            ...(recommend ? { recommended: recommend } : {}),
            ...(artifact ? { artifact } : {}),
            ...(stepId ? { stepId } : {}),
            ...(attempt !== undefined ? { attempt } : {}),
          });
          return { code: 0, out: JSON.stringify(result), err: "" };
        } catch (e) { return { code: 2, out: "", err: e instanceof Error ? e.message : String(e) }; }
      }
      if (!isExecutorSession(ctx)) return askCommand(rest, ctx);
      try {
        const id = core.tasks.requireAskingExecutor(ctx);
        if (rest.length !== 1) throw new Error("usage: pacer ask \"<one question>\"");
        await core.tasks.ask(ctx, id, rest[0]);
        return {code:0, out:"Question recorded; stop and wait for the answer.", err:""};
      } catch (e) { return {code:2, out:"", err:e instanceof Error ? e.message : String(e)}; }
    }
    case "host": {
      const { opts, pos } = parseFlags(rest, ["json"]);
      const [action, alias] = pos;
      const usage = "usage: pacer host list|check|setup|clean [alias] [--repo <path>] [--json]";
      if (!["list", "check", "setup", "clean"].includes(action) || (action !== "list" && !alias) || pos.length !== (action === "list" ? 1 : 2) || Object.keys(opts).some(k => !["json", "repo"].includes(k)) || opts.repo === true || (opts.repo && !["check", "setup"].includes(action)) || (action === "setup" && opts.json)) return { code: 2, out: "", err: usage };
      try {
        if (action === "list") {
          const rows = core.hosts.list(ctx);
          return { code: 0, out: opts.json ? JSON.stringify(rows) : rows.map(h => `${h.alias}  ${h.running}/${h.maxTasks} running  ${h.repos.join(", ")}`).join("\n") || "no hosts", err: "" };
        }
        if (action === "clean") {
          const r = await core.hosts.clean(ctx, alias);
          return { code: 0, out: opts.json ? JSON.stringify(r) : [...r.removed.map(id => `${id} removed`), ...r.kept.map(k => `${k.id} kept: ${k.reason}`)].join("\n") || "nothing to clean", err: "" };
        }
        const r = action === "setup" ? await core.hosts.confirmSetup(ctx, alias, str(opts.repo) ?? process.cwd(), async question => {
          if (!process.stdin.isTTY) { process.stdout.write(`${question} [y/N] (confirmation required)\n`); return false; }
          const rl = createInterface({ input: process.stdin, output: process.stdout });
          try { return /^y(?:es)?$/i.test((await rl.question(`${question} [y/N] `)).trim()); } finally { rl.close(); }
        }) : await core.hosts.check(ctx, alias, { repo: str(opts.repo) });
        return { code: r.ok ? 0 : 1, out: opts.json ? JSON.stringify(r) : r.checks.map(c => `${c.ok ? "ok " : "FAIL"} ${c.name}${!c.ok && c.detail ? `: ${c.detail}` : ""}`).join("\n"), err: "" };
      } catch (e) { return { code: 2, out: "", err: explain(e) }; }
    }
    case "mcp": {
      if (rest.length > 1 || (rest[0] !== undefined && rest[0] !== "--assistant"))
        return { code: 2, out: "", err: "usage: pacer mcp [--assistant]" };
      await runMcpStdio(() => fresh(ctx), { assistant: rest[0] === "--assistant" });
      return { code: 0, out: "", err: "", keepAlive: true };
    }
    case "api": {
      if (rest[0] !== "--stdio") return apiCommand(rest, ctx);
      if (rest.length !== 1) return { code: 2, out: "", err: "usage: pacer api --stdio" };
      if (legacySecrets) console.error(`pacer: ${LEGACY_CORE_SECRETS}`);
      async function* lines() {
        const decoder = new StringDecoder("utf8");
        let remainder = "";
        for await (const chunk of process.stdin) {
          remainder += typeof chunk === "string" ? chunk : decoder.write(chunk);
          let newline: number;
          while ((newline = remainder.indexOf("\n")) !== -1) {
            yield remainder.slice(0, newline);
            remainder = remainder.slice(newline + 1);
          }
        }
        remainder += decoder.end();
        if (remainder) yield remainder;
      }
      // Only Root's private post-edit hook holds this key.
      const nativeConfigKey = secrets.nativeConfigSyncKey;
      const rechecks: Promise<void>[] = [];
      await runStdio(() => fresh(ctx), lines(), line => { process.stdout.write(line); }, { opDeps: { ...cliDeps, diagnosticRecheck: pending => { rechecks.push(pending); } }, nativeConfigKey });
      // A diagnostics recheck started by an accepted fix still uses the plugins.
      await Promise.all(rechecks);
      await shutdownPlugins(ctx);
      return { code: 0, out: "", err: "", keepAlive: true };
    }
    case "serve": {
      if (rest.includes("--help") || rest.includes("-h")) return { code: 0, out: `usage: pacer serve [--port <n>]\n\nLocal HTTP service (default port ${DEFAULT_PORT}).`, err: "" };
      // Explicit process-local opt-in only: a serve child inherits the environment,
      // so env/argv detection would make it a second runtime-state publisher.
      markServeRegistry();
      const { opts } = parseFlags(rest, ["internal"]);
      const internal = opts.internal === true;
      const tokenRequired = `pacer serve --internal requires its credential in the secrets frame on stdin (${CORE_SECRETS_ENV}=${CORE_SECRETS_STDIN}); start it through the pacer front door${legacySecrets ? `; ${LEGACY_CORE_SECRETS}` : ""}`;
      if (internal && !nativeBootstrap && !secrets.internalToken) return { code: 2, out: "", err: tokenRequired };
      // Load or create the machine identity once so activity and task records carry its id; stamping never creates it.
      // Loads are single-flight per home, so identity operations that arrive first share this load.
      void ensureIdentity(ctx).catch(e => console.error(`pacer: machine identity unavailable: ${e instanceof Error ? e.message : String(e)}`));
      try {
        if (internal) {
          const pairedNative = configuredPairedNativeBootstrap(ctx, Number(ctx.env.PACER_PORT ?? DEFAULT_PORT), nativeBootstrap);
          // The authenticated parent channel carries the frame after its descriptors.
          if (pairedNative && secretsOnStdin) {
            secrets = readCoreSecrets();
            if (secrets.ownerKey) holdOwnerKey(secrets.ownerKey);
          }
          const internalToken = secrets.internalToken;
          if (!internalToken) return { code: 2, out: "", err: tokenRequired };
          const s = startServer(() => fresh(ctx), { internal: { token: internalToken }, supervisionWorker: true, backgroundWorker: true, ...(pairedNative ? {pairedNative} : {}) });
          // Best-effort cleanup starts only after the listener binds; the helper logs errors.
          void pruneUndoSnapshotsAtStartup(ctx);
          void terminalEnv(ctx.env, { cwd: ctx.home }).catch(() => undefined);
          process.stdout.write(`${JSON.stringify({ internal: { port: s.port } })}\n`);
          if (ctx.env.PACER_INTERNAL_PARENT_PIPE === "1") {
            // The front door owns the write end. EOF also arrives after SIGKILL,
            // when signal handlers in the parent cannot clean up its child.
            process.stdin.once("end", () => {
              void s.stop().finally(() => process.exit(0));
            });
            process.stdin.resume();
          }
          return { code: 0, out: "", err: "", keepAlive: true };
        }
        const s = startServer(() => fresh(ctx), { port: Number(str(opts.port) ?? ctx.env.PACER_PORT ?? DEFAULT_PORT), supervisionWorker: true, backgroundWorker: true });
        // Best-effort cleanup starts only after the listener binds; the helper logs errors.
        void pruneUndoSnapshotsAtStartup(ctx);
        ctx.env.PACER_PORT=String(s.port);
        // Routing's installed check reads the cached login PATH and never waits on a shell, so read it now.
        void terminalEnv(ctx.env, { cwd: ctx.home }).catch(() => undefined);
        return { code: 0, out: `pacer serve listening on http://127.0.0.1:${s.port} (token: ${ctx.pacerHome}/token)`, err: "", keepAlive: true };
      } catch (e) {
        return { code: 2, out: "", err: explain(e) };
      }
    }
    case "_task-history": {
      if (rest.length) return { code: 2, out: "", err: "usage: pacer _task-history" };
      const parentClosed = () => process.exit(0);
      if (ctx.env.PACER_HISTORY_PARENT_PIPE === "1") {
        process.stdin.once("end", parentClosed);
        process.stdin.resume();
      }
      try {
        await (await import("./tasks/history")).maintainTaskHistory(ctx);
        return { code: 0, out: "", err: "" };
      } catch (error) {
        return { code: 1, out: "", err: `pacer: task history maintenance failed: ${explain(error)}` };
      } finally {
        process.stdin.removeListener("end", parentClosed);
        process.stdin.pause();
      }
    }
    case "report": return reportCommand(rest, ctx);
    case "takeover": {
      const {opts,pos}=parseFlags(rest,["no-attach"]);
      if(pos.length!==1 || Object.keys(opts).some(k=>k!=="no-attach")) return {code:2,out:"",err:"usage: pacer takeover <task-id> [--no-attach]"};
      try {
        process.stderr.write("Taking over the headless run…\n");
        const result=await takeoverTask(ctx,pos[0]);
        process.stderr.write(`Take over: ${result.state}.\n`);
        if(opts["no-attach"]===true || result.state!=="driving")return {code:result.state==="ended"?1:0,out:result.attach.cli,err:""};
        return main(["attach",pos[0],"--control"],ctx);
      }catch(e){return {code:2,out:"",err:explain(e)};}
    }
    case "attach": {
      const {opts,pos}=parseFlags(rest,["replay","control","force","read-only"]);
      if(pos.length!==1 || Object.keys(opts).some(k=>!["replay","control","force","read-only","attempt","open"].includes(k))) return {code:2,out:"",err:"usage: pacer attach <task> [--read-only] [--control] [--force] [--replay] [--attempt <n>] [--open [terminal|tmux|orca]]"};
      if(opts.attempt!==undefined && (typeof opts.attempt!=="string" || !/^[1-9]\d*$/.test(opts.attempt))) return {code:2,out:"",err:"--attempt requires a positive integer"};
      try {
        if(opts.open!==undefined){
          const target=opts.open===true?'terminal':opts.open;
          if(!['terminal','tmux','orca'].includes(String(target)))throw Error('--open requires terminal, tmux or orca');
          const result=await openSession(ctx,pos[0],target as 'terminal'|'tmux'|'orca');
          return {code:0,out:result.opened?'Opened task session.':result.command??'',err:''};
        }
        if((await sessionInfo(ctx,pos[0],undefined,false)).host==='orca'){
          const result=await openSession(ctx,pos[0],'orca');return {code:result.opened?0:2,out:result.opened?'Opened task session.':'',err:result.opened?'':'This task no longer has an Orca terminal.'};
        }
        const attempt=opts.attempt===undefined?undefined:Number(opts.attempt);
        const dir=attachDirectory(ctx,pos[0],attempt);
        // Executors cannot send or answer (API-5); attaching must not type around that.
        const readOnly=opts["read-only"]===true||isExecutorSession(ctx);
        await attachSession(dir,{replay:opts.replay===true,control:opts.control===true,force:opts.force===true,readOnly,attempt,handBack:by=>Promise.resolve().then(()=>handBackTask(ctx,pos[0],by))},`pacer ${pos[0]}`);
        return {code:0,out:"",err:""};
      } catch(e) {return {code:2,out:"",err:explain(e)};}
    }
    case "_run":
      if (!rest[0]) return { code: 2, out: "", err: USAGE };
      try {
        const t = await (cliDeps.runTask ?? runTask)(fresh(ctx), rest[0]);
        return { code: t.state === "done" ? 0 : 1, out: "", err: "" };
      } catch (e) {
        return { code: 2, out: "", err: explain(e) };
      }
    case "help":
    case "--help":
    case "-h":
      return { code: 0, out: help(), err: "" };
    default: {
      const extra = findCommand(cmd);
      if (extra) return extra.run(rest, ctx);
      return { code: 2, out: "", err: `pacer: unknown command "${cmd}"\n${help()}` };
    }
  }
}

if (import.meta.main) {
  const r = await main(process.argv.slice(2));
  // Any command that stopped a kept-alive lane (stop, dispatch stop, session end) finishes releasing its worker first.
  await settleLiveReleases();
  const writes = await Promise.allSettled([
    ...(r.out ? [Bun.write(Bun.stdout, r.out.endsWith("\n") ? r.out : `${r.out}\n`)] : []),
    ...(r.err ? [Bun.write(Bun.stderr, r.err.endsWith("\n") ? r.err : `${r.err}\n`)] : []),
  ]);
  if (writes.some(result => result.status === "rejected")) process.exit(1);
  if (!r.keepAlive) process.exit(r.code);
}
