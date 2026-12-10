import { join } from "node:path";
import { mkdirSync, writeFileSync } from "node:fs";

/** Keep service-manager probes inside a fixture, including spawned native processes. */
export function fakeServiceManager(home: string): string {
  const bin = join(home, "bin");
  mkdirSync(bin, { recursive: true });
  for (const name of ["launchctl", "systemctl"]) writeFileSync(join(bin, name), "#!/bin/sh\nexit 1\n", { mode: 0o755 });
  return bin;
}

/** Obtain a currently closed ephemeral port, avoiding the real service's default. */
export function closedPort(): number {
  for (let attempt = 0; attempt < 20; attempt++) {
    const listener = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: () => new Response() });
    const port = listener.port;
    listener.stop(true);
    if (port && ![4317, 11434, 1234, 41343].includes(port)) return port;
  }
  throw new Error("Could not reserve a safe test port");
}

/** Build an isolated child environment, targeting its test server or a closed port. */
export function childEnv(home: string, port?: number): NodeJS.ProcessEnv & { HOME: string; PACER_HOME: string; PACER_PORT: string } {
  if (port === undefined) {
    port = closedPort();
  }
  if (!port || port === 4317 || port > 65535 || port < 1 || !Number.isInteger(port)) {
    throw new Error("Invalid test service port");
  }
  return { HOME: home, PACER_HOME: join(home, ".pacer"), PACER_PORT: String(port), OLLAMA_HOST: `http://127.0.0.1:${closedPort()}`, LMS_API_SERVER_INFO_PATH: process.env.LMS_API_SERVER_INFO_PATH };
}

/** Fail closed before launching a child with a constructed environment. */
export function pinnedEnv<T extends NodeJS.ProcessEnv>(env: T): T {
  const port = Number(env.PACER_PORT);
  if (!env.PACER_PORT || !Number.isInteger(port) || port < 1 || port > 65535 || port === 4317) {
    throw new Error("Invalid test service port");
  }
  return env;
}

/**
 * Environment for a compiled pacer that updates itself in a fixture (update-e2e). The signing refusal and the
 * self-repair opt-out keep it from the login keychain and the real install; a recording fake service manager is
 * first on PATH as a backstop for anything that looks one up by name.
 */
export function compiledUpdateEnv(home: string, releaseBase: string, basePath: string = process.env.PATH ?? "/usr/bin:/bin"): Record<string, string> {
  const env: Record<string, string | undefined> = {
    ...childEnv(home),
    PATH: `${fakeServiceManager(join(home, "fake-managers"))}:${basePath}`,
    PACER_RELEASE_BASE: releaseBase,
    PACER_REFUSE_REAL_SIGNING: "1",
    PACER_NO_SELF_REPAIR: "1",
  };
  return Object.fromEntries(Object.entries(env).filter((e): e is [string, string] => e[1] !== undefined));
}
