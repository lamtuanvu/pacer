import { readFileSync, writeFileSync, existsSync } from "node:fs";
import { join } from "node:path";
import { writeSessionVersion } from "../../../src/session/protocol";
import { ownProcessIdentity } from "../../../src/update/desktop/process-identity";
const dir = process.argv.at(-1)!;
const launch = JSON.parse(readFileSync(join(dir, "session.json"), "utf8"));
// Both records are made by the real TS writer, including the old optional identity.
writeSessionVersion(dir, process.env.LEGACY_MODE === "verified" ? ownProcessIdentity() : null);
const child = Bun.spawn(launch.argv, { cwd: launch.cwd, env: { PATH: "/bin:/usr/bin" },
  stdin: "ignore", stdout: Bun.file(join(dir, "stdout")), stderr: Bun.file(join(dir, "stderr")) });
writeFileSync(join(dir, "child"), String(child.pid));
let stopping = false;
const stop = () => { if (!stopping) { stopping = true; child.kill("SIGTERM"); } };
process.on("SIGTERM", stop);
process.on("SIGINT", stop);
const timer = setInterval(() => { if (existsSync(join(dir, "release"))) stop(); }, 20);
await child.exited;
clearInterval(timer);
writeFileSync(join(dir, "exit"), stopping ? "143" : String(child.exitCode));
