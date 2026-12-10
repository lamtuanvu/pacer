import { expect, test } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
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
    // An empty sandbox root has no homes to clean, so nothing runs; the runner itself is covered by `command` above.
    expect(await deleteSandboxKeychainItems(dir)).toEqual([]);
  } finally { rmSync(dir, { recursive: true, force: true }); }
});
