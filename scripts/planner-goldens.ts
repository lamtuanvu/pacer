/**
 * Generates `test/fixtures/planners/*.json`: what the TypeScript planners (claude-code, codex, cursor,
 * opencode) do in a throwaway HOME, step by step, for the Rust planners to replay byte for byte (S4.4).
 *
 *   bun run scripts/planner-goldens.ts
 *
 * Everything runs under one temp root: HOME, PACER_HOME, XDG and the agent config variables point there, and
 * `claude` is a recording stub that never reaches a real CLI. The script refuses to start if the process HOME
 * is anywhere else. Only the paths the root contributes are replaced by `$HOME`, `$BIN` and `$PACER_HOME`.
 */
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { createHash } from "node:crypto";

const root = realpathSync(mkdtempSync(join(tmpdir(), "pacer-planner-goldens-")));
const own = { HOME: root, PACER_HOME: join(root, ".pacer"), XDG_CONFIG_HOME: join(root, ".config"), TZ: "UTC" };
Object.assign(process.env, own);
for (const name of ["CLAUDE_CONFIG_DIR", "CODEX_HOME", "ORCA_USER_DATA_PATH", "PACER_ORCA_USER_DATA"]) delete process.env[name];
if (!process.env.HOME!.startsWith(tmpdir()) && !process.env.HOME!.startsWith(realpathSync(tmpdir()))) throw new Error("refusing to run outside a temp HOME");

const { agentConnect, agentDisconnect, agentPreview, agentUndo } = await import("../src/core/setup");
const { installPlanner } = await import("../src/install");
const { fakeCtx } = await import("../test/install-plugin-fixtures");
const { readManifest } = await import("../src/install/manifest");
const { shutdownPlugins } = await import("../src/plugins");

const NOW = 1700000000;
const PACER = "/opt/pacer/bin/pacer";
type Files = Record<string, string | { text: string; mode: number }>;
type Step =
  | { op: "preview" }
  | { op: "connect"; mcp?: boolean | null; mode?: "reconcile" }
  | { op: "undo" }
  | { op: "disconnect" }
  | { op: "edit"; path: string; text?: string; append?: string }
  | { op: "seed"; files: Files };
interface Scenario {
  name: string;
  agent: "claude-code" | "codex" | "cursor" | "opencode";
  files?: Files;
  strategy?: string;
  /** Extra service environment, `$HOME` expanded. */
  env?: Record<string, string>;
  /** `claude` is on PATH: `reject` makes `mcp add` fail. */
  claude?: "ok" | "reject";
  steps: Step[];
}

const USER_SETTINGS = `{
  "theme": "dark",
  "hooks": {
    "SessionStart": [
      { "hooks": [ { "type": "command", "command": "other-start" } ] }
    ]
  }
}
`;
const STATUSLINE = `#!/bin/sh
input=$(cat)
echo "user line"
exit 0
`;
const LEGACY_STATUSLINE = `#!/bin/sh
input=$(cat)
echo "user line"
# L4: cross-subscription pacing (legacy)
if [ -n "$input" ]; then
  echo legacy
fi
exit 0
`;
const OPENCODE_USER = `{
  // Keep this comment
  "mcp": {"context7": {"type": "remote", "url": "https://example.com/mcp"},},
  "theme": "dark",
}
`;
const CODEX_USER_CONFIG = `# Retain user comment
model = "fixture-model"
[mcp_servers.other]
command = "other"
`;
const CODEX_USER_HOOKS = `{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"other-codex"}]}]}}\n`;
const CURSOR_USER_MCP = `{\n  "mcpServers": {\n    "other": { "command": "other", "args": [] }\n  }\n}\n`;
const CURSOR_USER_HOOKS = `{\n  "version": 1,\n  "hooks": { "sessionStart": [ { "command": "other-cursor" } ] }\n}\n`;

const F = (path: string) => `$HOME/${path}`;
const connect = (extra: Partial<Extract<Step, { op: "connect" }>> = {}): Step => ({ op: "connect", ...extra });
const cycle: Step[] = [{ op: "preview" }, connect(), { op: "preview" }, connect(), { op: "undo" }, { op: "disconnect" }];

const scenarios: Scenario[] = [
  { name: "claude-code-fresh", agent: "claude-code", claude: "ok", steps: cycle },
  {
    name: "claude-code-user-config", agent: "claude-code", claude: "ok",
    files: {
      ".claude/settings.json": USER_SETTINGS, ".claude/CLAUDE.md": "# mine\n",
      ".claude/rules/model-delegation.md": "old rule\n", ".claude/scripts/budget/budget_status.py": "print(1)\n",
      ".claude/agents/delegation/b.md": "b\n", ".claude/agents/delegation/a.md": "a\n", "unrelated.txt": "keep\n",
    },
    steps: [{ op: "preview" }, connect(), { op: "edit", path: ".claude/settings.json", append: "\n" }, { op: "preview" }, connect(), { op: "disconnect" }],
  },
  {
    name: "claude-code-user-statusline-script", agent: "claude-code", claude: "ok",
    files: {
      ".claude/settings.json": `{"statusLine": {"type": "command", "command": "~/.claude/statusline.sh"}}\n`,
      ".claude/statusline.sh": { text: LEGACY_STATUSLINE, mode: 0o755 },
    },
    steps: [{ op: "preview" }, connect(), { op: "disconnect" }],
  },
  {
    name: "claude-code-foreign-statusline", agent: "claude-code", claude: "ok",
    files: { ".claude/settings.json": `{"statusLine": {"type": "command", "command": "my-line --fancy"}}\n` },
    steps: [{ op: "preview" }, connect(), { op: "disconnect" }],
  },
  {
    name: "claude-code-pacer-statusline-no-cli", agent: "claude-code",
    files: { ".claude/settings.json": `{"statusLine": {"type": "command", "command": "/old/pacer statusline"}}\n` },
    steps: [{ op: "preview" }, connect(), connect({ mcp: true }), connect({ mcp: false }), { op: "disconnect" }],
  },
  {
    name: "claude-code-malformed-settings", agent: "claude-code", claude: "ok",
    files: { ".claude/settings.json": `{ not json` },
    steps: [{ op: "preview" }, connect()],
  },
  {
    name: "claude-code-mcp", agent: "claude-code", claude: "ok",
    steps: [connect({ mcp: true }), connect({ mcp: true }), connect({ mcp: null }), connect({ mcp: false }), { op: "disconnect" }],
  },
  {
    name: "claude-code-mcp-add-rejected", agent: "claude-code", claude: "reject",
    steps: [connect({ mcp: true }), { op: "disconnect" }],
  },
  {
    name: "claude-code-reconcile", agent: "claude-code", claude: "ok",
    files: { ".claude/settings.json": USER_SETTINGS },
    steps: [connect(), { op: "edit", path: ".claude/settings.json", text: USER_SETTINGS }, connect({ mode: "reconcile" }), { op: "disconnect" }],
  },
  {
    name: "claude-code-account", agent: "claude-code", claude: "ok",
    strategy: "planner: claude-code#work\naccounts:\n  work:\n    kind: claude\n    home: $HOME/work-claude\nrunners:\n  claude-code#work: {}\n",
    files: { "work-claude/settings.json": USER_SETTINGS, ".claude/settings.json": "{\"theme\": \"other\"}\n" },
    steps: [{ op: "preview" }, connect(), { op: "undo" }, connect(), { op: "disconnect" }],
  },
  {
    name: "claude-code-edited-skill", agent: "claude-code", claude: "ok",
    steps: [connect(), { op: "edit", path: ".claude/skills/pacer/SKILL.md", append: "\nmy note\n" }, { op: "preview" }, connect(), { op: "disconnect" }],
  },

  { name: "codex-fresh", agent: "codex", steps: cycle },
  {
    name: "codex-user-config", agent: "codex",
    files: { ".codex/config.toml": CODEX_USER_CONFIG, ".codex/hooks.json": CODEX_USER_HOOKS, ".codex/AGENTS.md": "# User instructions\n\nKeep this text.\n", "unrelated.txt": "keep\n" },
    steps: [{ op: "preview" }, connect(), connect({ mcp: true }), connect({ mcp: true }), connect({ mcp: false }), { op: "disconnect" }],
  },
  {
    name: "codex-existing-mcp-table", agent: "codex",
    files: { ".codex/config.toml": `[mcp_servers.pacer]\ncommand = "mine"\n` },
    steps: [connect({ mcp: true }), connect({ mcp: false }), { op: "disconnect" }],
  },
  {
    name: "codex-home-skills", agent: "codex", env: { CODEX_HOME: "$HOME/codex-skills" },
    steps: [{ op: "preview" }, connect(), { op: "disconnect" }],
  },
  {
    name: "codex-account", agent: "codex",
    strategy: "planner: codex#work\naccounts:\n  work:\n    kind: codex\n    home: $HOME/work-codex\nrunners:\n  codex#work: {}\n",
    steps: [{ op: "preview" }, connect(), { op: "disconnect" }],
  },

  { name: "cursor-fresh", agent: "cursor", steps: cycle },
  {
    name: "cursor-user-config", agent: "cursor",
    files: { ".cursor/mcp.json": CURSOR_USER_MCP, ".cursor/hooks.json": CURSOR_USER_HOOKS },
    steps: [{ op: "preview" }, connect(), connect({ mcp: true }), connect({ mcp: false }), { op: "disconnect" }],
  },

  { name: "opencode-fresh", agent: "opencode", steps: cycle },
  {
    name: "opencode-user-config", agent: "opencode",
    files: { ".config/opencode/opencode.jsonc": OPENCODE_USER, ".config/opencode/AGENTS.md": "# mine\n" },
    steps: [{ op: "preview" }, connect(), connect({ mcp: true }), connect({ mcp: true }), connect({ mcp: false }), { op: "disconnect" }],
  },
  {
    name: "opencode-new-config", agent: "opencode",
    steps: [connect({ mcp: true }), connect({ mcp: false }), { op: "disconnect" }],
  },
  {
    name: "opencode-malformed-config", agent: "opencode",
    files: { ".config/opencode/opencode.json": "{ nope" },
    steps: [connect({ mcp: true }), connect({ mcp: null }), connect({ mcp: false })],
  },
];

const sha = (text: string) => createHash("sha256").update(text).digest("hex");
function tree(dir: string, skip: string): Record<string, { text?: string; sha256: string; size: number; mode: number }> {
  const out: Record<string, { text?: string; sha256: string; size: number; mode: number }> = {};
  const walk = (current: string) => {
    for (const entry of readdirSync(current, { withFileTypes: true })) {
      const path = join(current, entry.name);
      if (path === skip || entry.name === ".bin") continue;
      if (entry.isDirectory()) walk(path);
      else {
        const text = readFileSync(path, "utf8");
        const big = /\/skills\/pacer\/SKILL\.md$/.test(path);
        out[path] = { ...(big ? {} : { text }), sha256: sha(text), size: Buffer.byteLength(text), mode: statSync(path).mode & 0o777 };
      }
    }
  };
  walk(dir);
  return out;
}

async function run(scenario: Scenario) {
  const home = realpathSync(mkdtempSync(join(root, "h-")));
  const pacerHome = join(home, ".pacer"), bin = join(home, ".bin");
  mkdirSync(pacerHome, { mode: 0o700 });
  mkdirSync(bin, { mode: 0o700 });
  const expand = (text: string) => text.replaceAll("$HOME", home);
  const calls = join(bin, "calls.log"), state = join(bin, "registered");
  let claudePath: string | null = null;
  if (scenario.claude) {
    claudePath = join(bin, "claude");
    const reject = scenario.claude === "reject" ? `[ "$1 $2" = "mcp add" ] && exit 1\n` : "";
    writeFileSync(claudePath, `#!/bin/sh
printf '%s\\n' "$*" >> '${calls}'
${reject}case "$1 $2" in
  "mcp add") printf 1 > '${state}'; exit 0 ;;
  "mcp get") v=0; [ -e '${state}' ] && read v < '${state}'; [ "$v" = 1 ] && exit 0; exit 1 ;;
  "mcp remove") v=0; [ -e '${state}' ] && read v < '${state}'; if [ "$v" = 1 ]; then printf 0 > '${state}'; exit 0; fi; exit 1 ;;
esac
exit 0
`, { mode: 0o700 });
    chmodSync(claudePath, 0o700);
  }
  const seed = (files: Files) => {
    for (const [rel, value] of Object.entries(files)) {
      const path = join(home, rel), image = typeof value === "string" ? { text: value, mode: 0o600 } : value;
      mkdirSync(dirname(path), { recursive: true, mode: 0o700 });
      writeFileSync(path, expand(image.text), { mode: image.mode });
      chmodSync(path, image.mode);
    }
  };
  seed(scenario.files ?? {});
  if (scenario.strategy) writeFileSync(join(pacerHome, "strategy.yaml"), expand(scenario.strategy));
  const env: Record<string, string> = { PACER_BIN: PACER };
  for (const [key, value] of Object.entries(scenario.env ?? {})) env[key] = expand(value);
  // The XDG variable stays unset in the service, so the standard folders apply.
  const ctx = fakeCtx({ home, pacerHome, now: NOW, env, which: (name: string) => (name === "claude" ? claudePath : null) });
  const norm = (value: unknown): unknown =>
    JSON.parse(JSON.stringify(value).replaceAll(home, "$HOME").replaceAll(/\.pacer-bak-\d{8}-\d{6}/g, ".pacer-bak-STAMP"));
  const callLines = () => (existsSync(calls) ? readFileSync(calls, "utf8").split("\n").filter(Boolean) : []);
  const stripRevision = (manifest: any) => {
    for (const record of Object.values<any>(manifest.planners)) if (record.undoConnect) record.undoConnect.revision = "REVISION";
    return manifest;
  };
  const steps: unknown[] = [];
  for (const step of scenario.steps) {
    const before = callLines().length;
    let result: unknown = null, error: { code?: string; message: string } | null = null;
    try {
      if (step.op === "preview") {
        const p: any = await agentPreview(ctx, scenario.agent);
        result = { agent: p.agent, files: p.files, changes: p.changes, undo: p.undo, ...(p.detail === undefined ? {} : { detail: p.detail }), undoSnapshot: p.undoSnapshot ? { files: p.undoSnapshot.files } : undefined };
      } else if (step.op === "connect" && step.mcp === undefined && !step.mode) {
        const p: any = await agentPreview(ctx, scenario.agent);
        const r: any = await agentConnect(ctx, scenario.agent, { consent: true, preview_revision: p.revision });
        result = { installed: r.installed, undo: { available: r.undo.available, ...(r.undo.reason ? { reason: r.undo.reason } : {}) } };
      } else if (step.op === "connect") {
        const mcp = step.mcp === null || step.mcp === undefined ? {} : { mcp: step.mcp };
        const r: any = await installPlanner({ ctx, pacerArgv: [PACER], ...mcp, ...(step.mode ? { mode: step.mode } : {}) }, scenario.agent);
        result = { installed: r.touched, notes: r.notes };
      } else if (step.op === "undo") {
        const key = Object.keys(readManifest(ctx).planners).find(k => k === scenario.agent || k.startsWith(scenario.agent + "#"));
        const revision = key ? readManifest(ctx).planners[key]?.undoConnect?.revision : undefined;
        result = await agentUndo(ctx, scenario.agent, { consent: true, preview_revision: revision });
      } else if (step.op === "disconnect") {
        result = await agentDisconnect(ctx, scenario.agent);
      } else if (step.op === "edit") {
        const path = join(home, step.path);
        writeFileSync(path, step.text !== undefined ? expand(step.text) : readFileSync(path, "utf8") + (step.append ?? ""));
      } else seed(step.files);
    } catch (e) {
      error = { code: (e as { code?: string }).code, message: e instanceof Error ? e.message : String(e) };
    }
    steps.push({
      step,
      result: norm(result),
      ...(error ? { error: norm(error) } : {}),
      calls: callLines().slice(before),
      manifest: norm(stripRevision(JSON.parse(JSON.stringify(readManifest(ctx))))),
      tree: norm(tree(home, pacerHome)),
    });
  }
  const initial = scenario.files ?? {};
  await shutdownPlugins(ctx);
  const outcome = {
    schema: 1,
    scenario: scenario.name,
    agent: scenario.agent,
    now: NOW,
    pacerArgv: [PACER],
    claude: scenario.claude ?? null,
    strategy: scenario.strategy ?? null,
    env: scenario.env ?? {},
    files: initial,
    steps,
  };
  rmSync(home, { recursive: true, force: true });
  return outcome;
}

const outDir = join(import.meta.dir, "../test/fixtures/planners");
mkdirSync(outDir, { recursive: true });
const only = process.argv[2];
for (const scenario of scenarios) {
  if (only && scenario.name !== only) continue;
  const outcome = await run(scenario);
  writeFileSync(join(outDir, `${scenario.name}.json`), JSON.stringify(outcome, null, 2) + "\n");
  console.log(`wrote ${scenario.name}`);
}
rmSync(root, { recursive: true, force: true });
process.exit(0);
