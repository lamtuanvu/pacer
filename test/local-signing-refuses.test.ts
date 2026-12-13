import { expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createIdentity, findIdentity, signLocal, signingRun, signingToolsRefused } from "../scripts/lib/local-signing";

// A test that forgets to inject `run` or mock the module must not reach the login keychain.
test("the default runner refuses /usr/bin/security and codesign under test", async () => {
  expect(signingToolsRefused()).toBe(true);
  await expect(signingRun(["/usr/bin/security", "find-identity", "-v", "-p", "codesigning"], 1000)).rejects.toThrow("refusing to run /usr/bin/security");
  await expect(signingRun(["/usr/bin/codesign", "-d", "-r-", "/nonexistent"], 1000)).rejects.toThrow("refusing to run /usr/bin/codesign");
  // No identity, so a build made inside a test comes out unsigned instead of reaching the keychain.
  expect(await findIdentity()).toBeNull();
});

test("signLocal without a mock returns unsigned and createIdentity throws, before any system tool starts", async () => {
  const dir = mkdtempSync(join(tmpdir(), "no-real-signing-"));
  try {
    const binary = join(dir, "bin");
    writeFileSync(binary, "fixture");
    expect(await signLocal(binary, { platform: "darwin", log: () => {} })).toBe(false);
    await expect(signLocal(binary, { platform: "darwin", log: () => {}, run: (argv, timeout) => signingRun(argv, timeout) })).rejects.toThrow("refusing to run");
    await expect(createIdentity({ platform: "darwin", home: dir, log: () => {} })).rejects.toThrow("refusing to run");
  } finally { rmSync(dir, { recursive: true, force: true }); }
});

test("the refusal also holds in a child process that inherits only the test preload's environment variable", async () => {
  const child = Bun.spawn([process.execPath, "-e", `
    process.env.NODE_ENV = "production";
    const { signingRun } = await import(${JSON.stringify(join(import.meta.dir, "../scripts/lib/local-signing.ts"))});
    try { await signingRun(["/usr/bin/security", "find-identity"], 1000); console.log("RAN"); } catch (e) { console.log("REFUSED"); }
  `], { stdout: "pipe", stderr: "pipe", env: { ...process.env } });
  expect((await new Response(child.stdout).text()).trim()).toBe("REFUSED");
  await child.exited;
});

test("other default runners refuse the system tools too", async () => {
  const { command } = await import("../scripts/release/desktop-verify");
  await expect(command(["/usr/bin/security", "list-keychains"])).rejects.toThrow("refusing to run /usr/bin/security");
  const { deleteSandboxKeychainItems } = await import("../scripts/live/keychain");
  const dir = mkdtempSync(join(tmpdir(), "no-real-keychain-"));
  try {
    // One fixture home, so the cleanup reaches its default runner and `security delete-generic-password`.
    mkdirSync(join(dir, "home/identity"), { recursive: true });
    writeFileSync(join(dir, "home/identity/machine.json"), "{}");
    await expect(deleteSandboxKeychainItems(dir, undefined, join(dir, "unrelated-real-home"))).rejects.toThrow("refusing to run");
  } finally { rmSync(dir, { recursive: true, force: true }); }
});

// update-e2e builds a release and runs the compiled pacer's self-update. It is not run on a machine with a real
// install; this static check pins the environment it hands the child.
test("update-e2e gives the compiled pacer the signing refusal, no self-repair and a fake service manager first on PATH", async () => {
  const { compiledUpdateEnv } = await import("./child-env");
  const dir = mkdtempSync(join(tmpdir(), "update-e2e-env-"));
  try {
    const env = compiledUpdateEnv(dir, "file:///releases", "/usr/bin:/bin");
    expect(env.PACER_REFUSE_REAL_SIGNING).toBe("1");
    expect(env.PACER_NO_SELF_REPAIR).toBe("1");
    const first = env.PATH!.split(":")[0]!;
    expect(first.startsWith(dir)).toBe(true);
    for (const name of ["launchctl", "systemctl"]) expect(readFileSync(join(first, name), "utf8")).toContain("exit 1");
    expect(env.HOME).toBe(dir);
    const source = readFileSync(join(import.meta.dir, "update-e2e.test.ts"), "utf8");
    expect(source).toContain("compiledUpdateEnv(");
    expect(source).not.toMatch(/\.\.\.process\.env/);
  } finally { rmSync(dir, { recursive: true, force: true }); }
});
