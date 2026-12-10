import { expect, test } from "bun:test";
import { agentCliStubs, AGENT_CLI_NAMES } from "../scripts/lib/rust-ops";

test("agent CLI stubs record argv, exit 97 and shadow a real CLI earlier on PATH order", async () => {
  const stubs = agentCliStubs();
  try {
    expect(stubs.spawned()).toEqual([]);
    for (const name of AGENT_CLI_NAMES) {
      const child = Bun.spawn(["/bin/sh", "-c", `${name} mcp add pacer`], { env: { PATH: `${stubs.dir}:/usr/bin:/bin` }, stdout: "ignore", stderr: "ignore" });
      expect(await child.exited).toBe(97);
    }
    expect(stubs.spawned()).toEqual(AGENT_CLI_NAMES.map(name => `${name} mcp add pacer`));
  } finally { stubs.remove(); }
});
