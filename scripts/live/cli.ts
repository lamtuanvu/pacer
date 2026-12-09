import {exerciseNativeConfig} from "./native-config";
import { exerciseSettings } from './settings';
import { exercisePublication } from './publication';
import { exerciseIntegrations } from "./integrations";
import { copyFileSync, chmodSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import { atomicWrite, down, environmentScript, healthy, loadSession, readEvidence, record, renderReport, run, sandboxEnv, sessions, up } from "./core";
import { cleanupOta, exerciseOta, prepareOta } from "./ota";
import { buildOtaFixtures } from "./ota-build";
import { desktop, tui } from "./surfaces";
import { executorRefusal } from "./guard";
import { exerciseStrictGuard } from "./strict-guard";
import { exerciseUpdater } from "./updater";
import { exerciseRepair } from "./core-repair";
import { exerciseNativePluginStdio, exerciseNativeStdio } from "./native-stdio";
import { exerciseNativeHostEffects } from "./native-host-effects";
import { exerciseNativePluginOwner } from "./native-plugin-owner";
import { CONTROL_COMMANDS, controlMain } from "./control/cli";
import { buildUpgradeFixtures, cleanupUpgrade, forceUpgradeHandoverFailure, kickstartUpgradeService, startUpgradeService, upgradeIdentity, upgradeInstall, upgradeLogin, upgradePacer, UPGRADE_BUILDS, type UpgradeBuild } from "./upgrade";
import { armSessionStreamFault, type StreamFaultMode } from "./session-stream-fault";

const usage = `usage: bun run live <command> [--id <id>]
  up [--repo-template <dir>] [--seed ui|plugin-remove] [--front-door rust] [--native-test-ops] [--native-forward-echo] [--native-plugin-host] [--waiting-session-fixture] [--real-keychain]
     [--local-model-ports <ollama>,<lmstudio>] [--local-model-fixture <modes>] [--core-fixture <test/fixtures file>] [--native-forward-ops <ops>]
                                  start isolated service and disposable repo; ui seeds sample data;
                                  plugin-remove adds one inert removable plugin;
                                  --real-keychain uses the login Keychain instead of a security stub;
                                  fixture options need --native-test-ops;
                                  --native-plugin-host starts the service with PACER_NATIVE_PLUGIN_HOST=1
  ota prepare --from-app <path> --to-app <path>
                                  copy disposable OTA bundles (requires --id)
  ota build [--signer cert] [--initial-layout bridge|paired] [--fixture-continue-old-service] [--baseline-process-type Background|Standard] [--baseline-request-stages] [--cargo-target-dir <dir>] [--baseline-tag v0.22.0|v0.22.1]
                                  compile isolated signed native fixtures (requires --id);
                                  cert signs with a disposable pinned certificate
  ota exercise --scenario <name>  run a fixed native fixture scenario (requires --id)
  ota cleanup                    remove recorded OTA copies (requires --id)
  targets|inspect|act|wait|assert|capture|doctor --surface web|tray|tui|desktop --json
                                  inspect and control sandbox UI
  doctor --surface desktop --request-accessibility
                                  ask macOS to show Accessibility approval
  settings --id <id>              exercise fixed file-only settings save/reject/restore (seeded sandbox)
  publication --id <id>           exercise fixed TypeScript publication boundaries (seeded sandbox)
  integrations --id <id>          exercise fixed private integration refresh fixtures
  updater --id <id>               exercise fixed disposable CLI updater fixtures (ui-seeded sandbox)
  repair --id <id>                exercise fixed disposable core self-repair fixtures (ui-seeded sandbox)
  native-config --id <id>         exercise fixed native/forwarded config writes over stdio and HTTP
  native-stdio --id <id>          exercise fixed protocol-3 stdio exchange in a native test-ops sandbox
  native-host-effects --id <id> --forward-id <id>
                                  exercise fixed host.check jobs against the sandbox fake ssh host, comparing
                                  a native test-ops sandbox with a --native-forward-ops host.check sandbox
  native-plugin-stdio --id <id> [--stop-service]
                                  exercise fixed stdio plugin operations with the native host off and on
                                  (Rust front door; also on a sandbox stopped with down --keep);
                                  --stop-service stops an attached sandbox service mid-session
  native-plugin-owner --id <id>   crash, backoff, second-serve refusal and restart cycle of the
                                  service's plugin owner (--native-plugin-host sandbox)
  upgrade build|start --from prefeature|baseline|candidate|pacer -- <args...>|login [--screen <screen>]|fail-handover|install|kickstart|identity --task <id>|--terminal <id>|cleanup --id <id>
                                  service-upgrade fixtures on an unseeded sandbox stopped with down --keep (macOS)
  stream-fault arm --id <id> --mode lost-input-ack|read-response-timeout
                                  arm one scoped pacer-ssh RPC fault in this sandbox
  env                             print sandbox export lines
  pacer -- <args...>               run guarded checkout CLI in sandbox repo
  strict-guard                      exercise fixed native executor hook frames in the sandbox
  login [--screen <screen>]        print fresh single-use app login URL
  tui start|keys <keys...>|capture [--out <name>]|stop
  desktop [--app <path>]           launch built macOS app
  note [--behavior <b> --surface <s> --verdict PASS|FAIL|UNVERIFIED]
       [--steps <text>] <text>     record observed behavior
  attach <file>                   copy evidence into sandbox
  report                          render evidence/report.md
  status                          list sandboxes (or select --id)
  app-update build|handoff|serve|launch|observe|stop|reset  desktop app's own updater fixtures (ADR 0034)
  down [--keep]                   stop processes; --keep preserves evidence`;

export async function main(argv: string[], outer: NodeJS.ProcessEnv = process.env): Promise<number> {
  const [command, ...rest] = argv;
  if (!command || command === "--help" || command === "help") { console.log(usage); return 0; }
  if (CONTROL_COMMANDS.has(command) || command === "scenario") return controlMain(argv);
  // Only parse harness options before --, so guarded CLI options pass through untouched.
  const separator = rest.indexOf("--");
  const before = separator < 0 ? rest : rest.slice(0, separator);
  const forwarded = separator < 0 ? [] : rest.slice(separator + 1);
  const options = new Map<string, string>();
  const flags = new Set<string>();
  const positionals: string[] = [];
  const valueOptions = new Set(["--id", "--front-door", "--from-app", "--to-app", "--scenario", "--seed", "--repo-template", "--screen", "--out", "--app", "--behavior", "--surface", "--verdict", "--steps", "--signer", "--initial-layout", "--baseline-process-type", "--cargo-target-dir", "--baseline-tag", "--from", "--task", "--terminal", "--mode", "--local-model-ports", "--local-model-fixture", "--core-fixture", "--native-forward-ops", "--forward-id"]);
  for (let i = 0; i < before.length; i++) {
    const arg = before[i];
    if (valueOptions.has(arg)) {
      if (!before[i + 1] || before[i + 1].startsWith("--")) throw Error(`${arg} requires a value`);
      options.set(arg, before[++i]);
    } else if (["--keep", "--print", "--fixture-continue-old-service", "--baseline-request-stages", "--real-keychain", "--native-test-ops", "--native-forward-echo", "--native-plugin-host", "--stop-service", "--waiting-session-fixture"].includes(arg)) flags.add(arg);
    else if (arg.startsWith("--")) throw Error(`Unknown option: ${arg}`);
    else positionals.push(arg);
  }
  const id = options.get("--id");
  if (command !== "ota" && ["--from-app", "--to-app", "--scenario", "--signer", "--initial-layout", "--baseline-process-type"].some(key => options.has(key))) throw Error("OTA options require the ota command");
  if (!["ota", "app-update"].includes(command) && options.has("--cargo-target-dir")) throw Error("OTA options require the ota command");
  if (flags.has("--fixture-continue-old-service") && command !== "ota") throw Error("Fixture old-service choice requires OTA build");
  if (flags.has("--baseline-request-stages") && command !== "ota") throw Error("Baseline request stages require OTA build");
  if (options.has("--seed") && command !== "up") throw Error("--seed is only valid for up");
  if (options.has("--front-door") && command !== "up") throw Error("--front-door is only valid for up");
  if (flags.has("--real-keychain") && command !== "up") throw Error("--real-keychain is only valid for up");
  if (flags.has("--native-test-ops") && command !== "up") throw Error("--native-test-ops is only valid for up");
  if (flags.has("--native-forward-echo") && command !== "up") throw Error("--native-forward-echo is only valid for up");
  if (flags.has("--native-plugin-host") && command !== "up") throw Error("--native-plugin-host is only valid for up");
  if (flags.has("--stop-service") && command !== "native-plugin-stdio") throw Error("--stop-service is only valid for native-plugin-stdio");
  for (const key of ["--local-model-ports", "--local-model-fixture", "--core-fixture", "--native-forward-ops"]) if (options.has(key) && command !== "up") throw Error(`${key} is only valid for up`);
  if (flags.has("--waiting-session-fixture") && command !== "up") throw Error("--waiting-session-fixture is only valid for up");
  if (flags.has("--waiting-session-fixture") && options.has("--seed")) throw Error("--waiting-session-fixture cannot be combined with --seed");
  if (options.has("--forward-id") && command !== "native-host-effects") throw Error("--forward-id is only valid for native-host-effects");
  if (command === "up") {
    const fixtures = { localModelPorts: options.get("--local-model-ports"), localModelFixture: options.get("--local-model-fixture"), coreFixture: options.get("--core-fixture"), nativeForwardOps: options.get("--native-forward-ops") };
    console.log(JSON.stringify(await up(id, options.get("--repo-template"), undefined, options.get("--seed"), options.get("--front-door"), flags.has("--real-keychain"), flags.has("--native-test-ops"), flags.has("--native-forward-echo"), fixtures, flags.has("--waiting-session-fixture"), flags.has("--native-plugin-host")), null, 2));
    return 0;
  }
  if (command === "status") {
    const rows = id ? [loadSession(id)] : sessions();
    console.log(JSON.stringify(await Promise.all(rows.map(async session => ({ ...session, running: await healthy(session) }))), null, 2));
    return 0;
  }
  if (command === "stream-fault") {
    if (!id || positionals.length !== 1 || positionals[0] !== "arm" || forwarded.length ||
      flags.size || [...options.keys()].some(key => key !== "--id" && key !== "--mode"))
      throw Error("usage: live stream-fault arm --id <id> --mode lost-input-ack|read-response-timeout");
    const session = loadSession(id);
    if (!await healthy(session)) throw Error("session stream fault requires a running sandbox");
    const mode = options.get("--mode");
    if (mode !== "lost-input-ack" && mode !== "read-response-timeout")
      throw Error("unsupported session stream fault mode");
    const armed = armSessionStreamFault(session.root, mode as StreamFaultMode);
    record(session, { kind: "note", text: `Armed one-use pacer-ssh stream fault ${armed.mode} (${armed.id})` });
    console.log(JSON.stringify(armed));
    return 0;
  }
  if (command === "ota") {
    if (!id || positionals.length !== 1 || forwarded.length || [...flags].some(flag => !["--fixture-continue-old-service", "--baseline-request-stages"].includes(flag))) throw Error("usage: live ota build|prepare|exercise|cleanup --id <id>");
    const action = positionals[0];
    if (flags.has("--fixture-continue-old-service") && action !== "build") throw Error("Fixture old-service choice requires OTA build");
    if (flags.has("--baseline-request-stages") && action !== "build") throw Error("Baseline request stages require OTA build");
    const allowed = action === "prepare" ? ["--id", "--from-app", "--to-app"] : action === "exercise" ? ["--id", "--scenario"] : action === "build" ? ["--id", "--signer", "--initial-layout", "--baseline-process-type", "--cargo-target-dir", "--baseline-tag"] : ["--id"];
    if ([...options.keys()].some(key => !allowed.includes(key))) throw Error("Unsupported OTA option");
    if (action === "prepare") {
      if (!options.has("--from-app") || !options.has("--to-app")) throw Error("OTA prepare requires --from-app and --to-app");
      await prepareOta(id, options.get("--from-app")!, options.get("--to-app")!);
    } else if (action === "exercise") {
      if (!options.has("--scenario")) throw Error("OTA exercise requires --scenario");
      await exerciseOta(id, options.get("--scenario")!);
    } else if (action === "build") {
      const signer = options.get("--signer") ?? "adhoc";
      if (signer !== "adhoc" && signer !== "cert") throw Error("OTA build --signer must be adhoc or cert");
      const layout = options.get("--initial-layout") ?? "bridge";
      if (layout !== "bridge" && layout !== "paired") throw Error("OTA build --initial-layout must be bridge or paired");
      if (flags.has("--fixture-continue-old-service") && layout !== "paired") throw Error("Fixture old-service choice requires paired layout");
      const priority = options.get("--baseline-process-type") ?? "Background";
      if (priority !== "Background" && priority !== "Standard") throw Error("--baseline-process-type must be Background or Standard");
      if (priority === "Standard" && layout !== "paired") throw Error("Standard baseline requires paired layout");
      if (flags.has("--fixture-continue-old-service") && priority === "Standard" && !flags.has("--baseline-request-stages")) throw Error("Fixture Standard old-service choice requires paired Standard request stages");
      await buildOtaFixtures(id, signer, layout, flags.has("--fixture-continue-old-service"), priority, flags.has("--baseline-request-stages"), options.get("--cargo-target-dir"), options.get("--baseline-tag"));
    }
    else if (action === "cleanup") await cleanupOta(id);
    else throw Error("Unsupported OTA action");
    return 0;
  }
  if (command === "app-update") {
    // ADR 0034: the desktop app's own updater. See docs/testing/live-validation.md.
    const action = positionals[0];
    if (!id || positionals.length < 1 || positionals.length > (positionals[0] === "observe" ? 2 : 1) || forwarded.length || flags.size) throw Error("usage: live app-update build|handoff|serve|launch|observe|stop|reset --id <id> [--cargo-target-dir <dir>]");
    if ([...options.keys()].some(key => !["--id", ...(action === "build" ? ["--cargo-target-dir"] : [])].includes(key))) throw Error("Unsupported app-update option");
    const appUpdate = await import("./app-update");
    if (action === "build") await appUpdate.buildAppUpdateFixtures(id, options.get("--cargo-target-dir"));
    else if (action === "finish") {
      // Recovery for a build whose finalization failed: the updater key is read back from A.
      const { readOtaRecord } = await import("./ota");
      const shell = (await import("node:path")).join(readOtaRecord(id).sources[0].path, "Contents/MacOS/pacer");
      const record = readOtaRecord(id), { createHash } = await import("node:crypto");
      const text = Bun.spawnSync(["/usr/bin/strings", "-n", "60", shell], { stdout: "pipe" }).stdout.toString();
      let key: string | undefined;
      // The key is embedded without a terminator: take the prefix whose digest the lease recorded.
      for (const match of text.matchAll(/dW50cnVzdGVkIGNvbW1lbnQ6[A-Za-z0-9+/=]+/g))
        for (let end = 40; end <= match[0].length && !key; end++)
          if (createHash("sha256").update(match[0].slice(0, end)).digest("hex") === record.nativeFixture!.updaterKeySha256) key = match[0].slice(0, end);
      if (!key) throw Error("Updater key not found in the built app");
      appUpdate.finishAppUpdateBuild(id, key.trim());
    }
    else if (action === "serve") console.log(appUpdate.serveFeed(id));
    else if (action === "launch") { appUpdate.seedOwnedInstall(id); console.log(appUpdate.launchApp(id)); }
    else if (action === "stop") console.log(JSON.stringify(appUpdate.stopOwned(id)));
    else if (action === "reset") appUpdate.resetInstalledApp(id);
    else if (action === "observe") console.log(await appUpdate.observe(id, positionals[1] ?? "observation"));
    // The fixture service takes the sandbox's home and inner port: stop the sandbox's own service first.
    else if (action === "handoff") { const { stopService } = await import("./core"); await stopService(loadSession(id)); }
    else throw Error("Unsupported app-update action");
    return 0;
  }
  if (command === "upgrade") {
    const action = positionals[0];
    if (!id || positionals.length !== 1 || flags.size) throw Error("usage: live upgrade build|start|pacer|login [--screen <screen>]|fail-handover|install|kickstart|identity|cleanup --id <id>");
    const allowed = action === "start" ? ["--id", "--from"] : action === "identity" ? ["--id", "--task", "--terminal"] : action === "login" ? ["--id", "--screen"] : ["--id"];
    if ([...options.keys()].some(key => !allowed.includes(key))) throw Error("Unsupported upgrade option");
    if (action !== "pacer" && separator >= 0) throw Error("Forwarded arguments require live upgrade pacer");
    const session = loadSession(id);
    if (action === "build") await buildUpgradeFixtures(session);
    else if (action === "start") {
      const from = options.get("--from");
      if (!from || !Object.hasOwn(UPGRADE_BUILDS, from)) throw Error("live upgrade start needs --from prefeature|baseline|candidate");
      await startUpgradeService(session, from as UpgradeBuild);
    } else if (action === "pacer" || action === "install") {
      if (action === "pacer" && (separator < 0 || !forwarded.length)) throw Error("usage: live upgrade pacer --id <id> -- <args...>");
      const result = action === "pacer" ? await upgradePacer(session, forwarded) : await upgradeInstall(session);
      process.stdout.write(result.stdout); process.stderr.write(result.stderr);
      return result.code;
    } else if (action === "login") console.log((await upgradeLogin(session, options.get("--screen"))).stdout.trim());
    else if (action === "fail-handover") console.log(forceUpgradeHandoverFailure(session));
    else if (action === "kickstart") await kickstartUpgradeService(session);
    else if (action === "identity") console.log(JSON.stringify(upgradeIdentity(session, options.get("--task"), options.get("--terminal")), null, 2));
    else if (action === "cleanup") await cleanupUpgrade(session);
    else throw Error("Unsupported upgrade action");
    return 0;
  }
  if (command === "integrations") {
    if (!id || options.size !== 1 || positionals.length || separator >= 0 || flags.size) throw Error("usage: live integrations --id <id>");
    await exerciseIntegrations(loadSession(id));
    return 0;
  }
  if (command === "repair") {
    if (!id || options.size !== 1 || positionals.length || separator >= 0 || flags.size) throw Error("usage: live repair --id <id>");
    await exerciseRepair(loadSession(id));

    return 0;
  }
  if (command === "native-config") {
    if (!id || options.size !== 1 || positionals.length || separator >= 0 || flags.size) throw Error("usage: live native-config --id <id>");
    await exerciseNativeConfig(loadSession(id));
    return 0;
  }
  if (command === "native-host-effects") {
    const forward = options.get("--forward-id");
    if (!id || !forward || options.size !== 2 || positionals.length || separator >= 0 || flags.size) throw Error("usage: live native-host-effects --id <id> --forward-id <id>");
    await exerciseNativeHostEffects(loadSession(id), loadSession(forward));
    return 0;
  }
  if (command === "native-stdio") {
    if (!id || options.size !== 1 || positionals.length || separator >= 0 || flags.size) throw Error("usage: live native-stdio --id <id>");
    await exerciseNativeStdio(loadSession(id));
    return 0;
  }
  if (command === "native-plugin-stdio") {
    if (!id || options.size !== 1 || positionals.length || separator >= 0 || [...flags].some(flag => flag !== "--stop-service")) throw Error("usage: live native-plugin-stdio --id <id> [--stop-service]");
    await exerciseNativePluginStdio(loadSession(id), flags.has("--stop-service"));
    return 0;
  }
  if (command === "native-plugin-owner") {
    if (!id || options.size !== 1 || positionals.length || separator >= 0 || flags.size) throw Error("usage: live native-plugin-owner --id <id>");
    await exerciseNativePluginOwner(loadSession(id));
    return 0;
  }
  if (command === "updater") {
    if (!id || options.size !== 1 || positionals.length || separator >= 0 || flags.size) throw Error("usage: live updater --id <id>");
    await exerciseUpdater(loadSession(id));
    return 0;
  }
  if (command === "settings") {
    if (!id || options.size !== 1 || positionals.length || separator >= 0 || flags.size) throw Error("usage: live settings --id <id>");
    await exerciseSettings(loadSession(id));
    return 0;
  }
  if (command === "publication") {
    if (!id || options.size !== 1 || positionals.length || separator >= 0 || flags.size) throw Error("usage: live publication --id <id>");
    await exercisePublication(loadSession(id));
    return 0;
  }
  // The guarded shim only sees the scrubbed sandbox environment, so check the outer session here.
  const reason = command === "pacer" ? executorRefusal(forwarded, outer) : undefined;
  if (reason) {
    console.error(`Live validation guard refused: ${reason}`);
    return 3;
  }
  const session = loadSession(id);
  const env = sandboxEnv(session);
  switch (command) {
    case "env": process.stdout.write(environmentScript(session)); break;
    case "pacer":
    case "login": {
      if (command === "pacer" && (!forwarded.length || separator < 0)) throw Error("usage: live pacer [--id <id>] -- <args...>");
      const args = command === "pacer" ? forwarded : ["open", "--print", ...(options.has("--screen") ? [options.get("--screen")!] : [])];
      const result = await run([env.PACER_BIN!, ...args], session);
      process.stdout.write(result.stdout);
      process.stderr.write(result.stderr);
      return result.code;
    }
    case "strict-guard": {
      if (forwarded.length || positionals.length || session.frontDoor !== "rust") throw Error("strict-guard requires a Rust sandbox and no extra arguments");
      await exerciseStrictGuard(session, outer);
      break;
    }
    case "tui": console.log(await tui(session, positionals[0], positionals.slice(1), options.get("--out"))); break;
    case "desktop": console.log(desktop(session, options.get("--app"))); break;
    case "note": {
      const verdict = options.get("--verdict");
      if (verdict && !["PASS", "FAIL", "UNVERIFIED"].includes(verdict)) throw Error("verdict must be PASS, FAIL or UNVERIFIED");
      if (!positionals.length) throw Error("note requires observation text");
      record(session, { kind: "note", text: positionals.join(" "), behavior: options.get("--behavior"), surface: options.get("--surface"), steps: options.get("--steps"), verdict: verdict as "PASS" | "FAIL" | "UNVERIFIED" | undefined });
      break;
    }
    case "attach": {
      if (positionals.length !== 1) throw Error("attach requires one file path");
      const path = join(session.root, "evidence", `${Date.now()}-${basename(positionals[0])}`);
      copyFileSync(resolve(positionals[0]), path);
      chmodSync(path, 0o600);
      record(session, { kind: "attach", path });
      console.log(path);
      break;
    }
    case "report": {
      const path = join(session.root, "evidence/report.md");
      atomicWrite(path, renderReport(session, readEvidence(session)));
      console.log(path);
      break;
    }
    case "down": await down(session, flags.has("--keep")); break;
    default: throw Error(`Unknown command: ${command}\n${usage}`);
  }
  return 0;
}

if (import.meta.main) {
  try { process.exitCode = await main(process.argv.slice(2)); }
  catch (error) { console.error(`live: ${(error as Error).message}`); process.exitCode = 1; }
  // An OTA driver's event subscription and Desktop reference must not keep a finished
  // (or failed) exercise alive; the lease, not the driver, retires native participants.
  if (process.argv[2] === "ota" || process.argv[2] === "publication") process.exit(process.exitCode);
}
