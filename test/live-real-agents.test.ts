import { describe, expect, test } from "bun:test";
import { chmodSync, existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join, relative } from "node:path";
import { tmpDir, fakeCtx } from "./helpers";
import { agentHome, environmentScript, prepareRealAgents, REAL_AGENT_DROPPED_ENV, REAL_AGENTS_STRATEGY, sandboxEnv, validateRealAgents, type Session } from "../scripts/live/core";
import { guardedChildEnv } from "../scripts/live/guard";
import { CLAUDE_SUBSCRIPTION_ITEMS, installKeychainStub, prepareKeychain } from "../scripts/live/keychain";
import { refusedOp } from "../scripts/live/proxy";
import { authorizeSeedRepair } from "../scripts/live/repair";
import { main } from "../scripts/live/cli";
import { loadStrategy } from "../src/config/strategy";
import { defaultAccountFolder } from "../src/exec/account-folder";
import { claudeConfigFile, grantClaudeFolderTrust } from "../src/exec/claude-trust";

const REAL = homedir();
/** The person's agent config folders, as an inherited shell or agent session might name them. */
const REAL_AGENT_PATHS = [".claude", ".claude.json", ".codex", ".cursor", ".config", ".local/share"].map(p => join(REAL, p));

function session(over: Partial<Session> = {}): Session {
  const root = tmpDir();
  for (const dir of ["home", "bin", "repo"]) mkdirSync(join(root, dir), { recursive: true });
  return { id: "ra", root, port: 41001, innerPort: 41002, pid: 1, createdAt: "2026-12-11T00:00:00.000Z", realAgents: true, ...over };
}
const inside = (path: string, root: string) => !relative(root, path).startsWith("..") && !relative(root, path).startsWith("/");
/** Inherited settings that point at real agent folders or a paid authentication route. */
const hostile: NodeJS.ProcessEnv = {
  PATH: "/usr/bin:/bin", HOME: REAL, CLAUDE_CONFIG_DIR: join(REAL, ".claude"), CODEX_HOME: join(REAL, ".codex"), CURSOR_CONFIG_DIR: join(REAL, ".cursor"),
  XDG_CONFIG_HOME: join(REAL, ".config"), XDG_DATA_HOME: join(REAL, ".local/share"), OPENCODE_CONFIG: join(REAL, ".config/opencode/opencode.json"),
  ANTHROPIC_API_KEY: "sk-ant-test", ANTHROPIC_AUTH_TOKEN: "t", ANTHROPIC_BASE_URL: "https://example.invalid", CLAUDE_CODE_OAUTH_TOKEN: "o", CLAUDE_CODE_USE_BEDROCK: "1",
};

describe("--real-agents sandbox environment", () => {
  test("agents get a sandbox HOME and every agent config folder resolves inside the sandbox", () => {
    const s = session();
    const env = sandboxEnv(s, hostile);
    expect(env.HOME).toBe(agentHome(s.root));
    for (const key of ["HOME", "CODEX_HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME"]) expect(inside(env[key]!, s.root)).toBe(true);
    for (const key of REAL_AGENT_DROPPED_ENV.filter(k => !["CODEX_HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME"].includes(k))) expect(env[key]).toBeUndefined();
    // No value the sandbox hands an agent names a real agent folder.
    for (const value of Object.values(env)) for (const real of REAL_AGENT_PATHS) expect(String(value).split(":").some(part => part === real || part.startsWith(real + "/"))).toBe(false);
    expect(env.DISABLE_AUTOUPDATER).toBe("1");
  });

  test("a child process started with the sandbox env resolves ~/.claude, ~/.codex and ~/.cursor inside the sandbox", () => {
    const s = session();
    const env = sandboxEnv(s, { ...hostile, PATH: process.env.PATH });
    const r = Bun.spawnSync([process.execPath, "-e", "const {homedir}=require('node:os'),{join}=require('node:path');console.log(JSON.stringify([homedir(),join(homedir(),'.claude'),join(homedir(),'.claude.json'),process.env.CODEX_HOME,join(homedir(),'.cursor'),process.env.CLAUDE_CONFIG_DIR??null]))"], { env, stdout: "pipe", stderr: "pipe" });
    const [home, claude, claudeJson, codex, cursor, configDir] = JSON.parse(r.stdout.toString()) as (string | null)[];
    for (const path of [home, claude, claudeJson, codex, cursor]) {
      expect(inside(path!, s.root)).toBe(true);
      expect(REAL_AGENT_PATHS.some(real => path === real || path!.startsWith(real + "/"))).toBe(false);
    }
    expect(configDir).toBeNull();
  });

  test("pacer's own default account folders and guarded children use the sandbox HOME too", () => {
    const s = session();
    const env = sandboxEnv(s, hostile);
    const ctx = fakeCtx({ home: env.HOME!, pacerHome: join(s.root, "home") });
    for (const kind of ["claude", "codex"] as const) expect(inside(defaultAccountFolder(ctx, kind), s.root)).toBe(true);
    const child = guardedChildEnv(s, ["status"], hostile);
    expect(child.HOME).toBe(agentHome(s.root));
    expect(child.CLAUDE_CONFIG_DIR).toBeUndefined();
    expect(child.ANTHROPIC_API_KEY).toBeUndefined();
    expect(inside(child.CODEX_HOME!, s.root)).toBe(true);
  });

  test("pacer's Claude trust writer writes the sandbox .claude.json, never the person's", async () => {
    const s = session();
    prepareRealAgents(s.root);
    const env = sandboxEnv(s, hostile);
    const file = claudeConfigFile(env, env.HOME!);
    expect(file).toBe(join(agentHome(s.root), ".claude.json"));
    expect((await grantClaudeFolderTrust(file, join(s.root, "repo"))).status).toBe("granted");
    expect(JSON.parse(readFileSync(file, "utf8")).hasCompletedOnboarding).toBe(true);
  });

  test("login profiles and shell startup files cannot point agents back at real folders", () => {
    const s = session();
    const env = sandboxEnv(s, { ...hostile, PACER_LOGIN_ENV: "on", ZDOTDIR: REAL, BASH_ENV: join(REAL, ".bashrc"), ENV: join(REAL, ".profile"), CLAUDE_CODE_SSE_PORT: "1" });
    expect(env.PACER_LOGIN_ENV).toBe("off");
    for (const key of ["ZDOTDIR", "BASH_ENV", "ENV", "CLAUDE_CODE_SSE_PORT"]) expect(env[key]).toBeUndefined();
  });

  test("env.sh exports the sandbox agent folders and unsets the dropped settings", () => {
    const s = session();
    const script = environmentScript(s);
    expect(script).toContain(`export HOME='${agentHome(s.root)}'`);
    expect(script).toContain(`export CODEX_HOME='${join(agentHome(s.root), ".codex")}'`);
    expect(script).toMatch(/^unset .*\bCLAUDE_CONFIG_DIR\b.*\bANTHROPIC_API_KEY\b/m);
  });

  test("an ordinary unseeded sandbox keeps the caller's HOME and settings", () => {
    const s = session({ realAgents: undefined });
    const env = sandboxEnv(s, hostile);
    expect(env.HOME).toBe(REAL);
    expect(env.CLAUDE_CONFIG_DIR).toBe(join(REAL, ".claude"));
  });

  test("prepareRealAgents writes only inside the sandbox and its strategy loads", () => {
    const s = session();
    prepareRealAgents(s.root);
    const files = (dir: string): string[] => readdirSync(dir, { withFileTypes: true }).flatMap(e => e.isDirectory() ? files(join(dir, e.name)) : [join(dir, e.name)]);
    for (const file of files(s.root)) expect(inside(file, s.root)).toBe(true);
    expect(JSON.parse(readFileSync(join(agentHome(s.root), ".claude.json"), "utf8"))).toEqual({ hasCompletedOnboarding: true, theme: "dark" });
    expect(readFileSync(join(s.root, "home/strategy.yaml"), "utf8")).toBe(REAL_AGENTS_STRATEGY);
    const strategy = loadStrategy(fakeCtx({ home: agentHome(s.root), pacerHome: join(s.root, "home") }));
    expect(strategy.planner).toMatchObject({ agent: "codex" });
    expect(strategy.runners["claude-code"]?.model).toBe("sonnet");
    // The default account: its folder is the sandbox HOME's .claude, never a named real folder.
    expect(strategy.accounts["claude-code"]).toMatchObject({ source: "default", home: null });
  });

  test("--real-agents needs macOS and an unseeded sandbox without the real Keychain", async () => {
    expect(() => validateRealAgents(true, {}, "linux")).toThrow(/macOS/);
    expect(() => validateRealAgents(true, { seed: "ui" }, "darwin")).toThrow(/--seed/);
    expect(() => validateRealAgents(true, { realKeychain: true }, "darwin")).toThrow(/--real-keychain/);
    expect(() => validateRealAgents(true, { waitingFixture: true }, "darwin")).toThrow(/waiting/);
    expect(() => validateRealAgents(true, {}, "darwin")).not.toThrow();
    expect(() => validateRealAgents(false, { seed: "ui", realKeychain: true }, "linux")).not.toThrow();
    await expect(main(["status", "--real-agents"])).rejects.toThrow("--real-agents is only valid for up");
  });

  test("D8 still refuses agent.connect and its siblings in a --real-agents sandbox", async () => {
    const s = session();
    for (const op of ["agent.connect", "agent.disconnect", "agent.undo", "account.signin", "service.install"]) expect(refusedOp("POST", `/v3/ops/${op}`)).toBe(op);
    const req = new Request(`http://127.0.0.1:${s.port}/v3/ops/agent.connect`, { method: "POST", headers: { origin: `http://127.0.0.1:${s.port}`, "x-pacer-client": "app" }, body: JSON.stringify({ planner: "claude-code", consent: true }) });
    expect(await authorizeSeedRepair(s, req)).toBe(false);
  });
});

describe("--real-agents Keychain forwarding", () => {
  /** A stand-in for /usr/bin/security that records its argv, stdin and HOME and answers reads with a fixed value. */
  function fixture(forwarding = true) {
    const root = tmpDir(), bin = join(root, "bin"), store = join(root, "keychain"), realHome = join(root, "person"), log = join(root, "real.log");
    mkdirSync(realHome);
    const fake = join(root, "real-security");
    writeFileSync(fake, `#!/bin/sh\ninput=""\nif [ "$1" = "-i" ]; then input=$(cat); fi\nprintf '%s\\n' "$HOME|$*|$input" >> ${JSON.stringify(log)}\n[ "$1" = "find-generic-password" ] && echo forwarded-value\nexit 0\n`);
    chmodSync(fake, 0o755);
    installKeychainStub(bin, store, process.execPath, forwarding ? { security: fake, home: realHome, user: "person" } : undefined);
    const sh = (args: string[], stdin?: string) => {
      const r = Bun.spawnSync([join(bin, "security"), ...args], { env: { PATH: "/usr/bin:/bin", HOME: join(root, "sandbox-home") }, stdin: stdin === undefined ? "ignore" : Buffer.from(stdin), stdout: "pipe", stderr: "pipe" });
      return { code: r.exitCode ?? 1, stdout: r.stdout.toString(), stderr: r.stderr.toString() };
    };
    const real = () => existsSync(log) ? readFileSync(log, "utf8").split("\n").filter(Boolean) : [];
    return { sh, real, realHome, store };
  }

  test("only Claude Code's subscription items reach the real Keychain, with the person's HOME", () => {
    const { sh, real, realHome, store } = fixture();
    const read = sh(["find-generic-password", "-a", "person", "-w", "-s", "Claude Code-credentials"]);
    expect(read).toMatchObject({ code: 0, stdout: "forwarded-value\n" });
    const batch = `add-generic-password -U -a "person" -s "Claude Code-credentials" -X "7b7d" "${join(realHome, "Library/Keychains/login.keychain-db")}"\n`;
    expect(sh(["-i"], batch).code).toBe(0);
    expect(sh(["add-generic-password", "-U", "-a", "person", "-s", "Claude Code-credentials-overflow-a", "-w", "x"]).code).toBe(0);
    expect(real()).toEqual([
      `${realHome}|find-generic-password -a person -w -s Claude Code-credentials|`,
      `${realHome}|-i|${batch.trimEnd()}`,
      `${realHome}|add-generic-password -U -a person -s Claude Code-credentials-overflow-a -w x|`,
    ]);
    // Evidence names verbs and services only.
    const evidence = readFileSync(join(store, "forwarded.log"), "utf8");
    expect(evidence).toBe("find-generic-password Claude Code-credentials -> 0\nadd-generic-password Claude Code-credentials -> 0\nadd-generic-password Claude Code-credentials-overflow-a -> 0\n");
    expect(evidence).not.toContain("7b7d");
  });

  test("deletes, other accounts, the API-key item, hashed folders and mixed batches never reach the real Keychain", () => {
    const { sh, real } = fixture();
    expect(sh(["delete-generic-password", "-a", "person", "-s", "Claude Code-credentials"]).code).toBe(1);
    expect(sh(["find-generic-password", "-a", "someone-else", "-w", "-s", "Claude Code-credentials"]).code).toBe(44);
    expect(sh(["-i"], `delete-generic-password -a "person" -s "Claude Code-credentials"\n`).code).toBe(1);
    expect(sh(["-i"], `add-generic-password -U -a "person" -s "Claude Code-credentials" -X "00"\nadd-generic-password -U -s pacer -a machine-identity/abc -X 00\n`).code).toBe(1);
    // A paid API key and other config folders' sign-ins stay unreachable.
    expect(sh(["find-generic-password", "-a", "person", "-w", "-s", "Claude Code"]).code).toBe(44);
    expect(sh(["find-generic-password", "-a", "person", "-w", "-s", "Claude Code-credentials-0123abcd"]).code).toBe(44);
    // Pacer's own machine identity stays in the sandbox store.
    expect(sh(["-i"], `add-generic-password -U -s pacer -a machine-identity/abc -X 00ff\n`).code).toBe(0);
    expect(sh(["find-generic-password", "-s", "pacer", "-a", "machine-identity/abc", "-w"]).stdout).toBe("00ff\n");
    expect(real()).toEqual([]);
  });

  test("only the exact argument shapes Claude Code uses are forwarded", () => {
    const { sh, real, realHome, store } = fixture();
    const crafted = [
      ["add-generic-password", "-U", "-a", "person", "-s", "Claude Code-credentials", "-s", "Other Item", "-X", "00"],
      ["find-generic-password", "-a", "person", "-w", "-s", "Claude Code-credentials", "-sOther"],
      ["find-generic-password", "-a", "person", "-a", "victim", "-w", "-s", "Claude Code-credentials"],
      ["add-generic-password", "-U", "-A", "-a", "person", "-s", "Claude Code-credentials", "-X", "00"],
      ["add-generic-password", "-U", "-T", "/bin/sh", "-a", "person", "-s", "Claude Code-credentials", "-X", "00"],
      ["add-generic-password", "-U", "-a", "person", "-s", "Claude Code-credentials", "-X", "00", "-w", "x"],
      ["add-generic-password", "-U", "-a", "person", "-s", "Claude Code-credentials"],
      ["find-generic-password", "-a", "person", "-s", "Claude Code-credentials", "/tmp/other.keychain-db"],
      ["dump-keychain", "-s", "Claude Code-credentials"],
    ];
    for (const args of crafted) expect(sh(args).code).not.toBe(0);
    expect(sh(["-i"], `add-generic-password -U -a "person" -s "Claude Code-credentials" -s "Other" -X "00"\n`).code).toBe(1);
    expect(sh(["-i"], `add-generic-password -U -a "person" -s "Claude Code-credentials" -X "a\\" -s \\"Other"\n`).code).toBe(1);
    expect(sh(["-i"], `add-generic-password -U -a 'person' -s "Claude Code-credentials" -X "00"\n`).code).toBe(1);
    expect(sh(["add-generic-password", "-U", "-a", "person", "-s", "Claude Code-credentials", "-X", "zz"]).code).toBe(1);
    expect(real()).toEqual([]);
    // Refusals are evidence too; no value appears.
    const evidence = readFileSync(join(store, "forwarded.log"), "utf8").split("\n").filter(Boolean);
    expect(evidence.length).toBe(crafted.length + 4);
    expect(evidence.every(line => line.startsWith("refused "))).toBe(true);
    expect(evidence.join("\n")).not.toContain("Other");
    // The login Keychain path Claude Code passes on writes is accepted.
    expect(sh(["find-generic-password", "-a", "person", "-s", "Claude Code-credentials", join(realHome, "Library/Keychains/login.keychain-db")]).code).toBe(0);
    expect(real().length).toBe(1);
  });

  test("an ordinary sandbox forwards nothing, and only --real-agents installs forwarding", () => {
    const { sh, real } = fixture(false);
    expect(sh(["find-generic-password", "-a", "person", "-w", "-s", "Claude Code-credentials"]).code).toBe(44);
    expect(real()).toEqual([]);
    expect(CLAUDE_SUBSCRIPTION_ITEMS).not.toContain("Claude Code");
    for (const realAgents of [false, true]) {
      const root = tmpDir();
      mkdirSync(join(root, "bin"));
      prepareKeychain({ root, ...(realAgents ? { realAgents: true as const } : {}) }, { security: "/nonexistent/security", home: "/nonexistent", user: "person" });
      expect(readFileSync(join(root, "bin/security"), "utf8").includes(`"security":"/nonexistent/security"`)).toBe(realAgents);
    }
  });
});
