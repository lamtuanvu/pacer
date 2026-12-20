#!/usr/bin/env bun
/**
 * Writes test/fixtures/m3-n6/plugin-list.json: what the TypeScript core answers to `plugin list --json`
 * for the bundled-plugin scenarios the Rust acceptance suite (crates/acceptance/tests/bundled_plugins.rs)
 * compares against. Each scenario runs in a temporary HOME and PACER_HOME; nothing real is touched.
 *
 *   bun scripts/m3-n6-fixtures.ts
 */
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { consentNames } from "../src/plugins/registry";
import { manifest as designManifest } from "../plugins/pacer-design/manifest";

const STRATEGY = "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\n";
const ROOT = join(import.meta.dir, "..");

interface Scenario {
  /** Written to the strategy file before the steps run. */
  strategy?: string;
  /** Plugin folders created under PACER_HOME/plugins (id -> manifest). */
  folders?: Record<string, unknown>;
  /** Files under $HOME (path -> content; a shebang line makes it executable). */
  files?: Record<string, string>;
  /** Plugin folders (ids from `folders`) made unreadable (mode 000) after they are written. */
  unreadable?: string[];
  /** Extra environment (values may use $HOME). */
  env?: Record<string, string>;
  /** `pacer` argument lists to run before the list. */
  steps?: string[][];
  /** Write this strategy after the steps (a hand-made grant). */
  strategyAfter?: string;
}

const shadow = (id: string) => ({ id, version: "9.9.9", publisher: "fixture", host: ">=1.0.0", tier: "free", reentrant: false, entry: "run.sh", capabilities: [{ name: "log" }], contributes: { usage: { providers: ["fixture"] } } });

/** What `pacer canvas enable design` records (it needs a terminal, so the grant is written the way `registry.enable` does). */
const yamlList = (xs: readonly string[]) => `[${xs.join(", ")}]`;
const names = consentNames(designManifest);
const DESIGN_GRANT = `${STRATEGY}plugins:\n  installed:\n    pacer-design:\n      version: ${designManifest.version}\n      capabilities: ${yamlList(designManifest.capabilities.map(c => c.name))}\n      surfaces: []\n      policy: false\n`
  + Object.entries(names).filter(([, v]) => v.length).map(([k, v]) => `      ${k}: ${yamlList(v)}\n`).join("");

const SCENARIOS: Record<string, Scenario> = {
  default: {},
  "design-on": { strategyAfter: DESIGN_GRANT },
  "design-stale-grant": { strategyAfter: `${STRATEGY}plugins:\n  installed:\n    pacer-design:\n      version: 0.0.1\n      capabilities: [fs.tree]\n      policy: false\n` },
  "classify-disabled": { steps: [["plugin", "disable", "pacer-classify"]] },
  "usage-shadowed": { folders: { "pacer-usage": shadow("pacer-usage") } },
  "sibling-present": { files: { "pacer-assistant-pacer": "" }, env: { PACER_ASSISTANT_PACER_BIN: "$HOME/pacer-assistant-pacer" } },
  "design-granted-but-disabled": { strategyAfter: `${DESIGN_GRANT}  disabled: [pacer-design]\n` },
  "host-range-refused": { folders: { "fx-future": { ...shadow("fx-future"), host: ">=99.0.0" } } },
  "unreadable-shadow-folder": { folders: { "pacer-usage": shadow("pacer-usage") }, unreadable: ["pacer-usage"] },
  "sibling-outdated": { files: { "bin/pacer-assistant-pacer": "#!/bin/sh\necho pacer 0.0.1\n" }, env: { PACER_CORE_ARGV: '["$HOME/bin/pacer-core"]' } },
  "sibling-current": { files: { "bin/pacer-assistant-pacer": `#!/bin/sh\necho pacer ${JSON.parse(readFileSync(join(ROOT, "package.json"), "utf8")).version}\n` }, env: { PACER_CORE_ARGV: '["$HOME/bin/pacer-core"]' } },
};

async function run(name: string, s: Scenario) {
  const dir = mkdtempSync(join(tmpdir(), "pacer-n6-"));
  const home = join(dir, "home"), pacerHome = join(dir, "ph");
  mkdirSync(home, { recursive: true }); mkdirSync(join(pacerHome, "plugins"), { recursive: true });
  chmodSync(join(pacerHome, "plugins"), 0o755);
  writeFileSync(join(pacerHome, "strategy.yaml"), s.strategy ?? STRATEGY);
  for (const [path, content] of Object.entries(s.files ?? {})) {
    const file = join(home, path);
    mkdirSync(join(file, ".."), { recursive: true });
    writeFileSync(file, content);
    if (content.startsWith("#!")) chmodSync(file, 0o755);
  }
  for (const [id, manifest] of Object.entries(s.folders ?? {})) {
    const folder = join(pacerHome, "plugins", id);
    mkdirSync(folder, { recursive: true });
    chmodSync(folder, 0o755);
    writeFileSync(join(folder, "pacer-plugin.json"), JSON.stringify(manifest));
    writeFileSync(join(folder, "run.sh"), "#!/bin/sh\n"); chmodSync(join(folder, "run.sh"), 0o755);
  }
  for (const id of s.unreadable ?? []) chmodSync(join(pacerHome, "plugins", id), 0o000);
  const env: Record<string, string> = { ...process.env as Record<string, string>, HOME: home, PACER_HOME: pacerHome, PACER_CORE: "off", PACER_LOGIN_ENV: "off" };
  for (const [k, v] of Object.entries(s.env ?? {})) env[k] = v.replaceAll("$HOME", home);
  const pacer = (args: string[]) => Bun.spawnSync(["bun", join(ROOT, "src/cli.ts"), ...args], { env, cwd: dir, stdout: "pipe", stderr: "pipe" });
  for (const step of s.steps ?? []) {
    const r = pacer(step);
    if (r.exitCode !== 0) throw new Error(`${name}: ${step.join(" ")} failed: ${r.stderr.toString()}`);
  }
  if (s.strategyAfter) writeFileSync(join(pacerHome, "strategy.yaml"), s.strategyAfter);
  const list = pacer(["plugin", "list", "--json"]);
  if (list.exitCode !== 0) throw new Error(`${name}: plugin list failed: ${list.stderr.toString()}`);
  const strategy = readFileSync(join(pacerHome, "strategy.yaml"), "utf8");
  for (const id of s.unreadable ?? []) chmodSync(join(pacerHome, "plugins", id), 0o755);
  rmSync(dir, { recursive: true, force: true });
  return { strategy, folders: s.folders ?? {}, files: s.files ?? {}, unreadable: s.unreadable ?? [], env: s.env ?? {}, list: JSON.parse(list.stdout.toString()) };
}

const out: Record<string, unknown> = {};
for (const [name, scenario] of Object.entries(SCENARIOS)) out[name] = await run(name, scenario);
mkdirSync(join(ROOT, "test/fixtures/m3-n6"), { recursive: true });
writeFileSync(join(ROOT, "test/fixtures/m3-n6/plugin-list.json"), JSON.stringify(out, null, 2) + "\n");
console.log(`wrote ${Object.keys(out).length} scenarios`);
