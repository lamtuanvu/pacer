import { expect, test } from "bun:test";
import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";

const tauriDir = join(import.meta.dir, "..", "desktop", "src-tauri");
const config = JSON.parse(readFileSync(join(tauriDir, "tauri.conf.json"), "utf8"));
const csp = String(config.app.security.csp);
const directives = new Map(csp.split(";").map(part => part.trim()).filter(Boolean).map(part => {
  const [name, ...values] = part.split(/\s+/);
  return [name, values.join(" ")] as const;
}));

test("desktop CSP frames only loopback canvas previews (SEC-8)", () => {
  expect(directives.get("frame-src")).toBe("http://127.0.0.1:*/canvas-preview/");
});

test("every other desktop CSP directive is unchanged", () => {
  const others = Object.fromEntries([...directives].filter(([name]) => name !== "frame-src"));
  expect(others).toEqual({
    "default-src": "'self'",
    "script-src": "'self'",
    "style-src": "'self'",
    "connect-src": "'self' ipc: http://ipc.localhost",
    "img-src": "'self' blob: data:",
    "base-uri": "'none'",
  });
});

test("no capability grants a remote or loopback URL scope to the preview frame", () => {
  const dir = join(tauriDir, "capabilities");
  const files = readdirSync(dir).filter(name => name.endsWith(".json"));
  expect(files.length).toBeGreaterThan(0);
  for (const file of files) {
    const capability = JSON.parse(readFileSync(join(dir, file), "utf8"));
    expect(capability.remote).toBeUndefined();
    expect(capability.local).toBe(true);
    expect(JSON.stringify(capability)).not.toMatch(/https?:\/\/|127\.0\.0\.1|localhost|"urls"/);
  }
});
