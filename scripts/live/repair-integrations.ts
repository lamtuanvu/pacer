import { existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { openOps } from "../lib/rust-ops";
import { ensureNotifierStubs, record, type Session } from "./core";

/** How the planner hooks quote an argv into one command string (the installer's `shellCommand`). */
const shq = (value: string): string => /^[A-Za-z0-9_\/.:=@%+-]+$/.test(value) ? value : `'${value.replace(/'/g, "'\\''")}'`;
const shellCommand = (argv: string[]): string => argv.map(shq).join(" ");

/** Fixed fixture only. Manager capture is not evidence of a real installation. */
export async function exerciseIntegrationSelection(
  session: Session, root: string, front: string, core: string,
): Promise<void> {
  if (!Number.isInteger(session.port) || session.port < 1 || session.port > 65535 || session.port === 4317) {
    throw Error("Integration fixture requires the recorded nondefault sandbox port");
  }
  const home = join(root, "integration-home");
  mkdirSync(home, { mode: 0o700 }); // Exclusive: refuse partial/reused state.
  // This fixture runs the front, core and an op child with a system-only PATH; recording notifier stubs lead it so no real OS notifier is reachable.
  const stubBin = ensureNotifierStubs(join(root, "notifier"));
  const codex = join(home, ".codex"), claude = join(home, ".claude");
  const env = {
    HOME: home, PACER_HOME: join(home, ".pacer"), PACER_BIN: front,
    CODEX_HOME: codex, CLAUDE_CONFIG_DIR: claude,
    XDG_CONFIG_HOME: join(home, ".config"), XDG_CACHE_HOME: join(home, ".cache"),
    TMPDIR: join(home, "tmp"), PATH: `${stubBin}:/usr/bin:/bin:/usr/sbin:/sbin`,
    PACER_NO_UPDATE_CHECK: "1", PACER_NO_SELF_REPAIR: "1",
    PACER_PORT: String(session.port), LANG: "C",
  };
  mkdirSync(env.TMPDIR, { mode: 0o700 });
  const must = (ok: boolean, message: string) => { if (!ok) throw Error(message); };
  const run = async (argv: string[], extra: Record<string, string> = {}, stdin?: string) => {
    const child = Bun.spawn(argv, {
      cwd: home, env: { ...env, ...extra }, stdin: stdin === undefined ? "ignore" : new Blob([stdin]), stdout: "pipe", stderr: "pipe", timeout: 10000,
    });
    const [code, stdout, stderr] = await Promise.all([
      child.exited, new Response(child.stdout).text(), new Response(child.stderr).text(),
    ]);
    record(session, { kind: "command", argv, code, stdout, stderr });
    return { code, stdout, stderr };
  };
  // setup has no read-only success mode. Its invalid/help argument exits in the
  // initial parser, before detection, config writes or manager operations.
  const forwarded = await run([front, "setup", "--help"]);
  const direct = await run([core, "setup", "--help"]);
  must(forwarded.code === 2 && JSON.stringify(forwarded) === JSON.stringify(direct), "Setup parser forwarding differs from sibling core");
  must(!existsSync(codex) && !existsSync(claude), "Setup parser probe wrote planner configuration");
  must(!existsSync(env.PACER_HOME) || (readdirSync(env.PACER_HOME).join(",") === "run" && readdirSync(join(env.PACER_HOME, "run")).join(",") === "core-version.json"), "Setup parser probe wrote more than the Core startup version marker");
  record(session, { kind: "note", behavior: "Rust forwarded setup parser", surface: "compiled CLI", verdict: "PASS", text: "Installed Rust front and sibling core returned identical setup usage refusal with no configuration beyond the optional Core startup version marker. This covers parser forwarding only, not successful onboarding." });

  // The connect runs through the front door in-process (`pacer api --stdio`); it hands the file plan to the
  // sibling core next to `front`, which is the pair under test, so the core is left on.
  const ops = await openOps({ binary: front, home, env: { ...env, PACER_CORE: undefined } });
  let failed = false;
  try {
    const preview = await ops.call("agent.preview", { agent: "codex" }) as { revision: string };
    await ops.call("agent.connect", { agent: "codex", consent: true, preview_revision: preview.revision });
    // openOps puts its own recording agent stubs (claude, codex, cursor, opencode) ahead of this PATH for the op child only (the setup and hook probes above run no agent); the notifier stubs lead the rest of it; none may have started.
    must(ops.spawnedAgents().length === 0, `agent.connect started an agent CLI: ${ops.spawnedAgents().join("; ")}`);
  } catch (error) { failed = true; throw error; }
  finally {
    // Keep the first error: a close() failure (for example a recorded agent start) only surfaces when nothing else failed.
    try { await ops.close(); } catch (error) { if (!failed) throw error; }
  }
  const hooks = JSON.parse(readFileSync(join(codex, "hooks.json"), "utf8"));
  const actual = hooks.hooks.SessionStart[0].hooks[0].command;
  must(actual === shellCommand([front, "status", "--hook", "codex"]), "Generated planner hook did not select installed Rust front");
  must(!readFileSync(join(codex, "AGENTS.md"), "utf8").includes(core), "Planner policy selected companion directly");
  record(session, { kind: "note", behavior: "Planner PACER_BIN selection", surface: "actual Codex installer", verdict: "PASS", text: "Actual installer generated the exact installed Rust executable status hook in disposable CODEX_HOME; no MCP registration, tool credentials or agent subprocess. Hook execution against a running service is separate evidence." });

  // No executors/providers or native login indicators are installed. The fixed
  // disabled policy exercises rendering without authorizing delegated work.
  writeFileSync(join(env.PACER_HOME, "strategy.yaml"),
    "accounts: {personal: {kind: codex}}\nplanner: codex#personal\nrunners: {}\n", { mode: 0o600, flag: "wx" });
  const input = JSON.stringify({ cwd: home, hook_event_name: "SessionStart" });
  const policy = { PACER: "off" };
  const hook = await run([front, "status", "--hook", "codex"], policy, input);
  const coreHook = await run([core, "status", "--hook", "codex"], policy, input);
  must(hook.code === 0 && hook.stderr === "" && hook.stdout.trim() ===
    "pacer delegation policy is OFF for this session (PACER=off). Do the work directly.",
    "Generated hook did not render the fixed disabled policy");
  must(JSON.stringify(hook) === JSON.stringify(coreHook), "Generated Rust hook differs from direct Core");
  const executorHook = await run([front, "status", "--hook", "codex"],
    { ...policy, PACER_ROLE: "executor" }, input);
  must(executorHook.code === 0 && executorHook.stdout === "" && executorHook.stderr === "",
    "Executor session received planner hook policy");
  record(session, { kind: "note", behavior: "Generated Rust planner hook execution", surface: "compiled CLI", verdict: "PASS", text: "Exact generated hook argv executed without a shell with fixed JSON stdin and disabled private strategy; rendered nontrivial policy matched direct Core. Executor-role control returned no planner output. No agent trust acceptance or delegated execution claimed." });

  // The service-installer half drove the TypeScript service backend in-process with a fixed manager capture.
  // The Rust front door can only reach launchctl/systemctl through `service.install` with a real manager on
  // PATH, which this fixture must never allow, so the behavior is reported unverified rather than probed.
  for (const platform of ["darwin", "linux"])
    record(session, { kind: "note", behavior: `Service PACER_BIN selection (${platform})`, surface: "actual installer/fixed manager capture", verdict: "UNVERIFIED",
      text: "No in-process fake service manager is reachable from the Rust front door; the fixture no longer drives the TypeScript service backend. Covered by the Rust crate tests (crates/install service_manager) only." });
}
