import { sessionHost } from "./production-host";
import { join } from "node:path";
if (process.env.LEGACY_MODE?.startsWith("sibling")) {
  // Keep the captured production host unchanged; add one direct child here.
  const sibling = Bun.spawn(["/bin/sh", "-c", 'trap "" TERM; while [ ! -f "$HOME/release" ]; do /bin/sleep 0.05; done'], {
    detached: true, stdin: "ignore", stdout: "ignore", stderr: "ignore",
  });
  await Bun.write(join(process.env.HOME!, "sibling"), String(sibling.pid));
}
process.exit(await sessionHost(process.argv.at(-1)!));
