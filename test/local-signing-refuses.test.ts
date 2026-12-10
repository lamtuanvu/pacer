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
  await expect(findIdentity()).rejects.toThrow("refusing to run");
});

test("signLocal and createIdentity without a mock fail before any system tool starts", async () => {
  const dir = mkdtempSync(join(tmpdir(), "no-real-signing-"));
  try {
    const binary = join(dir, "bin");
    writeFileSync(binary, "fixture");
    await expect(signLocal(binary, { platform: "darwin", log: () => {} })).rejects.toThrow("refusing to run");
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
