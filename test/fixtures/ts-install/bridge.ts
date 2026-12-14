// Run the shipped updater implementation with only the service restart effect redirected
// to the new Rust CLI's recording Fake manager. No real manager or release host is used.
import { runUpdate } from "../../../src/update/update";
import { releaseFetch } from "../../../src/update/fetch";
import { readFileSync, writeFileSync } from "node:fs";

const target = process.env.PACER_BIN!;
const result = await runUpdate({ check: false, to: process.env.TS_UPGRADE_VERSION, noReinstall: true }, {
  env: process.env,
  execPath: target,
  standalone: true,
  version: "0.0.1",
  platform: { os: process.platform === "darwin" ? "darwin" : "linux", arch: process.arch === "arm64" ? "arm64" : "x64" },
  fetch: releaseFetch,
  pacerHome: process.env.PACER_HOME,
  restartService: async () => {
    // Replacement has completed. The legacy companion must remain intact until Rust starts.
    writeFileSync(process.env.TS_UPGRADE_CORE_SNAPSHOT!, readFileSync(`${target}-core`));
    const p = Bun.spawn([target, "service", "restart"], { env: process.env, stdout: "pipe", stderr: "pipe" });
    const [out, err, code] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text(), p.exited]);
    if (code !== 0) throw Error(out + err);
    return true;
  },
});
console.log(result.out);
console.error(result.err);
process.exitCode = result.code;
