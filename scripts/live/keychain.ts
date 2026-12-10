import { chmodSync, existsSync, mkdirSync, readdirSync, writeFileSync } from "node:fs";
import { homedir, userInfo } from "node:os";
import { join } from "node:path";
import { homeTag } from "../../src/identity/key-store";
import { defaultRun } from "../../src/ctx";
import type { RunFn } from "../../src/types";
import type { Session } from "./core";

/**
 * A `security` stand-in that keeps generic passwords as files under `store`, so a sandbox never writes the login
 * Keychain. It prints values the way `security -w` does: text when printable, hex otherwise.
 */
/**
 * The login Keychain items Claude Code keeps its subscription sign-in in (the default config folder's names, its
 * two overflow slots and its write probe). A `--real-agents` sandbox forwards only these to the real `security`.
 * The API-key item `Claude Code` is deliberately absent: a sandbox never authenticates with a paid API key.
 */
export const CLAUDE_SUBSCRIPTION_ITEMS = ["Claude Code-credentials", "Claude Code-credentials-overflow-a", "Claude Code-credentials-overflow-b", "Claude Code-write-check"] as const;
/** Where forwarded calls go: the real `security`, run with the real HOME (it finds the login Keychain there) for one user. */
export interface KeychainForward { security: string; home: string; user: string }

export function installKeychainStub(bin: string, store: string, bun = process.execPath, forward?: KeychainForward): void {
  mkdirSync(bin, { recursive: true, mode: 0o700 });
  mkdirSync(store, { recursive: true, mode: 0o700 });
  writeFileSync(join(bin, "security"), `#!${bun}
const { existsSync, readFileSync, rmSync, writeFileSync } = require("node:fs");
const store = ${JSON.stringify(store)};
const forward = ${JSON.stringify(forward ?? null)};
const services = new Set(${JSON.stringify(CLAUDE_SUBSCRIPTION_ITEMS)});
const flag = (a, f) => { const i = a.indexOf(f); return i < 0 ? "" : a[i + 1] ?? ""; };
// Claude Code quotes values on its security -i lines: add-generic-password -U -a "user" -s "service" -X "hex".
const words = line => [...line.matchAll(/"((?:[^"\\\\]|\\\\.)*)"|(\\S+)/g)].map(m => m[1] !== undefined ? m[1].replace(/\\\\(.)/g, "$1") : m[2]);
// A call names Claude Code when any word does; only the exact argument shapes Claude Code uses are forwarded,
// so a repeated, attached or extra option (a second -s, -sOther, -A, -T) cannot reach another item or change access.
const claude = a => forward !== null && a.some(w => w.includes("Claude Code"));
const loginKeychain = forward && forward.home + "/Library/Keychains/login.keychain-db";
function service(a) {
  const options = a[0] === "find-generic-password" ? { "-a": true, "-s": true, "-w": false }
    : a[0] === "add-generic-password" ? { "-U": false, "-a": true, "-s": true, "-X": true, "-w": true } : null;
  if (!options) return null;
  const seen = {};
  for (let i = 1; i < a.length; i++) {
    const w = a[i];
    if (Object.hasOwn(options, w)) {
      if (Object.hasOwn(seen, w)) return null;
      if (!options[w]) { seen[w] = true; continue; }
      if (i + 1 >= a.length) return null;
      seen[w] = a[++i];
    } else if (i === a.length - 1 && w === loginKeychain) continue;
    else return null;
  }
  if (seen["-a"] !== forward.user || !services.has(seen["-s"])) return null;
  if (seen["-X"] !== undefined && !/^[0-9a-fA-F]*$/.test(seen["-X"])) return null;
  if (a[0] === "add-generic-password" && (seen["-X"] === undefined) === (typeof seen["-w"] !== "string")) return null;
  return seen["-s"];
}
// Evidence of forwarded and refused calls: the verb, a known service name and the exit code, never a value.
function log(lines) { require("node:fs").appendFileSync(require("node:path").join(store, "forwarded.log"), lines.join("\\n") + "\\n", { mode: 0o600 }); }
const named = a => service(a) ?? (services.has(flag(a, "-s")) ? flag(a, "-s") : "<other>");
function real(args, a, input) {
  const r = require("node:child_process").spawnSync(forward.security, args, { input, stdio: [input === undefined ? "ignore" : "pipe", "inherit", "inherit"], env: { ...process.env, HOME: forward.home } });
  const code = r.status ?? 1;
  log(a.map(x => x[0] + " " + service(x) + " -> " + code));
  return code;
}
function refuse(a) {
  log(["refused " + String(a[0]).replace(/[^a-z-]/g, "") + " " + named(a)]);
  process.stderr.write("Live validation keychain stub refused " + a[0] + "\\n");
  // A refused read looks like a missing item (the paid API-key item, another folder's sign-in); writes fail.
  return a[0] === "find-generic-password" ? 44 : 1;
}
function one(a) {
  const file = require("node:path").join(store, flag(a, "-s") + "." + flag(a, "-a").replaceAll("/", "_"));
  switch (a[0]) {
    case "add-generic-password": writeFileSync(file, flag(a, "-X"), { mode: 0o600 }); return 0;
    case "find-generic-password": {
      if (!existsSync(file)) return 44;
      if (!a.includes("-w")) return 0;
      const v = Buffer.from(readFileSync(file, "utf8"), "hex");
      process.stdout.write(([...v].every(b => b >= 0x20 && b < 0x7f) ? v.toString("latin1") : v.toString("hex")) + "\\n");
      return 0;
    }
    case "delete-generic-password": if (!existsSync(file)) return 44; rmSync(file); return 0;
  }
  return 1;
}
const args = process.argv.slice(2);
if (args[0] === "-i") {
  const input = readFileSync(0, "utf8"), lines = input.split("\\n").filter(Boolean), parsed = lines.map(words);
  if (parsed.some(claude)) {
    // Claude's own batch goes to the real Keychain whole; a batch that mixes in anything else is refused.
    // Escapes or single quotes could make the real security -i read the line differently from this tokenizer.
    const bad = parsed.find((a, i) => service(a) === null || /[\\\\']/.test(lines[i]));
    process.exit(bad ? refuse(bad) : real(["-i"], parsed, input));
  }
  for (const line of lines) { const code = one(line.split(" ")); if (code) process.exit(code); }
  process.exit(0);
}
if (claude(args)) process.exit(service(args) !== null ? real(args, [args]) : refuse(args));
process.exit(one(args));
`);
  chmodSync(join(bin, "security"), 0o755);
}

/** Put the stub first on the sandbox PATH unless the session opted into the real Keychain. */
export function prepareKeychain(session: Pick<Session, "root" | "realKeychain" | "realAgents">, forward: KeychainForward = realClaudeForward()): void {
  if (!session.realKeychain) installKeychainStub(join(session.root, "bin"), join(session.root, "keychain"), process.execPath, session.realAgents ? forward : undefined);
}
/** The real `security`, the real HOME and the current user: Claude Code's sign-in as the person's own sessions see it. */
export function realClaudeForward(): KeychainForward {
  return { security: "/usr/bin/security", home: homedir(), user: userInfo().username };
}

const PREFIXES = ["machine-identity", "machine-identity-staging", "machine-install-salt"];

/**
 * Delete the machine identity items of every pacer home in a real-Keychain sandbox: `home`, and any copy made
 * directly under the sandbox root. Refuses, before deleting anything, if a home has the real home's tag.
 */
export async function deleteSandboxKeychainItems(root: string, run: RunFn = defaultRun, realHome = join(homedir(), ".pacer")): Promise<string[]> {
  const homes = readdirSync(root, { withFileTypes: true })
    .filter(d => d.isDirectory() && existsSync(join(root, d.name, "identity", "machine.json")))
    .map(d => join(root, d.name));
  if (existsSync(join(root, "home")) && !homes.includes(join(root, "home"))) homes.push(join(root, "home"));
  const realTag = homeTag({ pacerHome: realHome });
  const tags = homes.map(pacerHome => homeTag({ pacerHome }));
  if (tags.includes(realTag)) throw Error("Refusing Keychain cleanup: a sandbox home has the real pacer home's tag");
  const security = existsSync("/usr/bin/security") ? "/usr/bin/security" : "security";
  const deleted: string[] = [];
  for (const tag of tags) for (const prefix of PREFIXES) {
    const account = `${prefix}/${tag}`;
    const r = await run([security, "delete-generic-password", "-s", "pacer", "-a", account], 10000);
    if (r.code === 0) deleted.push(account);
    else if (r.code !== 44) throw Error(`Keychain cleanup failed for ${account} (exit ${r.code})`);
  }
  return deleted;
}
