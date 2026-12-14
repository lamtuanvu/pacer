// The release updater and its refresh/restart decisions run unchanged. Only external
// process and service-manager effects are redirected to the private replacement/Fake.
import { root } from "./pinned";
import { readFileSync, writeFileSync, copyFileSync, realpathSync, existsSync } from "node:fs";
import { join } from "node:path";
import { strict as assert } from "node:assert";
import { Database } from "bun:sqlite";
const { runUpdate } = await import(`${root}/src/update/update.ts`);
const { releaseFetch } = await import(`${root}/src/update/fetch.ts`);
const { refreshIntegrations, refreshStrategy } = await import(`${root}/src/commands/update-refresh.ts`);
const { restartAfterUpdate, servicePath, plist, unit, parsePlistDictionary } = await import(`${root}/src/service/index.ts`);
const { restartAroundWork } = await import(`${root}/src/service/upgrade.ts`);
const { readManifest } = await import(`${root}/src/install/manifest.ts`);
const { readOwner } = await import(`${root}/src/install/owner.ts`);
const { parseUpdateRecord } = await import(`${root}/src/update/desktop/types.ts`);
const { ensureAdmission } = await import(`${root}/src/update/desktop/admission.ts`);
const { readSnapshotFile } = await import(`${root}/src/install/undo-store.ts`);
const { parseManifest } = await import(`${root}/src/update/manifest.ts`);
const target = process.env.PACER_BIN!;
const events: string[] = [];
async function replacement(argv: string[]) {
  const p = Bun.spawn(argv, { env: process.env, stdout: "pipe", stderr: "pipe" });
  const [stdout, stderr, code] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text(), p.exited]);
  return { stdout, stderr, code };
}
const ctx = {
  home: process.env.HOME!, pacerHome: process.env.PACER_HOME!, env: process.env,
  now: Math.floor(Date.now()/1000), which: () => null,
  run: async (argv: string[]) => {
    if (argv[0].startsWith("/") && realpathSync(argv[0]) === realpathSync(target)) { events.push(argv.slice(1).join(" ")); return replacement(argv); }
    // restartAfterUpdate/serviceBackend decide whether to restart; intercept only the
    // manager command, never invoke launchctl/systemctl (including via PATH).
    if ((argv[0] === "launchctl" && argv[1] === "kickstart") ||
        (argv[0] === "systemctl" && argv[2] === "restart")) {
      events.push("manager-restart"); return replacement([target, "service", "restart"]);
    }
    if (argv[0] === "systemctl" && argv[2] === "daemon-reload") return { code: 0, stdout: "", stderr: "" };
    throw Error(`unexpected external effect: ${argv.join(" ")}`);
  },
};
// Release-native readers prove these fixtures belong to the tagged schemas.
if (!readManifest(ctx).planners["claude-code"] || !readOwner(ctx)) throw Error("invalid install formats");
const snapshot = readSnapshotFile(ctx, "claude-code", join(ctx.home, ".claude/settings.json"), { revision: "rev-ts-upgrade", beforeHash: "057c817c6a65ba4c95e68d754eaf8323b5714e95d5ecb624049f5afe95e47ba4", size: 17 });
assert.equal(snapshot?.text, readFileSync(join(import.meta.dir, "settings.before.json"), "utf8"));
assert.equal(snapshot?.mode, 0o600);
function recording(name: string): string {
  return readFileSync(join(import.meta.dir, name), "utf8")
    .replaceAll("$PACER_HOME", ctx.pacerHome).replaceAll("$HOME", ctx.home)
    .replaceAll("$BIN", target.slice(0, target.lastIndexOf("/")))
    .replaceAll("$LABEL", process.env.PACER_TEST_SERVICE_LABEL!)
    .replaceAll("$PORT", process.env.PACER_PORT!);
}
const renderCtx = { ...ctx, env: { ...ctx.env, PATH: "/usr/bin:/bin" } };
assert.deepEqual(parsePlistDictionary(recording("service-darwin.plist")),
  parsePlistDictionary(plist(renderCtx, [target], process.env.PACER_TEST_SERVICE_LABEL)));
assert.equal(recording("service-linux.service"), unit(renderCtx, [target]));
const historical = parsePlistDictionary(recording("service-darwin-background.plist"));
assert.equal(historical.ProcessType, "Background");
const manifest = readFileSync(join(import.meta.dir, "release-manifest.json"), "utf8").replace(/\$(?:CORE_|PLUGIN_)?SHA256/g, "0".repeat(64));
assert.equal(parseManifest(JSON.parse(manifest)).assets.length, 4);
parseUpdateRecord(JSON.parse(readFileSync(join(ctx.pacerHome, "desktop-updates/ts-fixture.json"), "utf8")));
const db = new Database(join(ctx.pacerHome, "desktop-updates/admission.sqlite"));
const admission = ensureAdmission(db, false);
if (admission.reservation !== "tx-ts-existing" || admission.leases.length !== 1) throw Error("invalid admission fixture");
db.close();
const result = await runUpdate({ check: false, to: process.env.TS_UPGRADE_VERSION,
  ...(process.env.TS_UPGRADE_NO_REINSTALL === "1" ? { noReinstall: true } : {}) }, {
  env: process.env, execPath: target, standalone: true, version: "0.22.0",
  platform: { os: process.platform === "darwin" ? "darwin" : "linux", arch: process.arch === "arm64" ? "arm64" : "x64" },
  fetch: releaseFetch, pacerHome: ctx.pacerHome,
  refreshIntegrations: async (path: string) => {
    events.push("refresh");
    writeFileSync(process.env.TS_UPGRADE_CORE_SNAPSHOT!, readFileSync(`${target}-core`));
    const lines = await refreshIntegrations(ctx, path);
    assert.equal(existsSync(`${target}-core`), false, "refresh must enter Rust first-start cleanup");
    return lines;
  },
  migrateStrategy: () => refreshStrategy(ctx),
  restartService: async (path: string, version: string) => {
    events.push("restart-decision");
    if (process.env.TS_UPGRADE_NO_REINSTALL === "1") writeFileSync(process.env.TS_UPGRADE_CORE_SNAPSHOT!, readFileSync(`${target}-core`));
    // servicePath is fixed by the release. Mirror only the sandbox registration path
    // for its binary/format checks; the effect still targets our unique Fake label.
    const native = process.platform === "darwin"
      ? join(ctx.home, `Library/LaunchAgents/${process.env.PACER_TEST_SERVICE_LABEL}.plist`)
      : join(ctx.home, `.config/systemd/user/${process.env.PACER_TEST_SERVICE_LABEL}.service`);
    copyFileSync(native, servicePath(ctx, process.platform));
    return restartAroundWork(ctx, () => restartAfterUpdate(ctx, path, {
      label: process.env.PACER_TEST_SERVICE_LABEL, argv: [target],
    }), { expectedVersion: version, prefix: (v: string) => `Updated to v${v}.`,
      deps: { expectedPid: Number(readFileSync(join(process.env.PACER_TEST_SERVICE_ROOT!, "pid"), "utf8")), healthTimeoutMs: 2000 } });
  },
});
writeFileSync(process.env.TS_UPGRADE_EVENTS!, JSON.stringify(events));
console.log(result.out);
console.error(result.err);
process.exitCode = result.code;
