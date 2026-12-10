import { expect, test } from "bun:test";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";

// Discovery is on in a fresh home (ADR 0013), and the Rust `serve` runs the LAN radio. A harness that
// starts a service must therefore say off, or its home must, so no test or live run reaches the host's
// network. This guards the harnesses statically: it fails when a spawn of `serve` (or a fixture service
// registration) has no `PACER_DISCOVERY` or fixture state `enabled: false` in its file or in a module it imports.
const root = join(import.meta.dir, "..");
/** An actual assignment of off (an env entry or a call that writes the off state), not a mention. */
const SAYS_OFF = /PACER_DISCOVERY["']?\s*[:=]\s*["']off["']|["']PACER_DISCOVERY["']\s*,\s*["']off["']|\bseedDiscoveryOff\(/;
/** Comments never count as saying off. */
const stripComments = (text: string) => text.replace(/\/\*[\s\S]*?\*\//g, "").replace(/^\s*\/\/.*$/gm, "").replace(/\s\/\/ .*$/gm, "");

/** Spawn sites (a line of the file) that are safe for the stated reason; the rest of the file is still checked. */
const ALLOWED: Record<string, { site: RegExp; why: string }[]> = {
  "scripts/live/control/worker.ts": [{ site: /import\.meta\.path,\s*"serve"/, why: "spawns its own `serve` worker, not the pacer service" }],
  "test/desktop-update-native-compiled.test.ts": [{ site: /run\(\[executable,"serve"/, why: "runs a fixture binary that only prints a descriptor" }],
};
const withoutAllowed = (rel: string, text: string) => (ALLOWED[rel] ?? []).reduce((t, { site }) => t.split("\n").filter(line => !site.test(line)).join("\n"), text);

function files(dir: string, ext: RegExp, out: string[] = []): string[] {
  if (!existsSync(dir)) return out;
  for (const name of readdirSync(dir)) {
    if (name === "node_modules" || name === "target") continue;
    const path = join(dir, name);
    if (statSync(path).isDirectory()) files(path, ext, out); else if (ext.test(name)) out.push(path);
  }
  return out;
}
const read = (path: string) => readFileSync(path, "utf8");
const saysOff = (text: string) => SAYS_OFF.test(stripComments(text));

/** The file's text plus the text of the relative modules it imports (one level). */
function withImports(path: string): string {
  const text = read(path);
  const extra = [...text.matchAll(/from\s+["'](\.[^"']+)["']|import\(["'](\.[^"']+)["']\)/g)].map(m => m[1] ?? m[2]).flatMap(spec => {
    const base = resolve(dirname(path), spec);
    return [base, `${base}.ts`, `${base}.tsx`, join(base, "index.ts")].filter(p => existsSync(p) && statSync(p).isFile());
  }).map(read);
  return [text, ...extra].join("\n");
}

// A spawn call whose argv array holds "serve". The TypeScript core (`src/cli.ts serve`) has no radio.
const SPAWN_SERVE = /\b(?:Bun\.spawn(?:Sync)?|spawn(?:Sync|Pinned|Service|Serve)?|execFile(?:Sync)?|exec|launch|run|startService)\s*\(\s*(?:[\w.]+\s*,\s*)?\[(?:(?!src\/cli\.ts)[^\]\n])*["']serve["']/;
// Under scripts/ an argv built first and a fixture service registration also start a service.
const SCRIPT_SERVE = /\bargv\s*=\s*\[(?:(?!src\/cli\.ts)[^\]\n])*["']serve["']|\bfixturePlist\s*\(|["']bootstrap["']/;

test("every harness that spawns `serve` or registers a fixture service says discovery is off", () => {
  const ts = [...files(join(root, "test"), /\.tsx?$/), ...files(join(root, "scripts"), /\.tsx?$/)].filter(p => p !== import.meta.path);
  const offenders = ts.filter(path => {
    const rel = relative(root, path);
    const text = withoutAllowed(rel, stripComments(read(path)));
    const starts = SPAWN_SERVE.test(text) || rel.startsWith("scripts/") && SCRIPT_SERVE.test(text);
    return starts && !saysOff(withoutAllowed(rel, withImports(path)));
  }).map(path => relative(root, path));
  expect(offenders).toEqual([]);
});

test("every Rust test that runs `pacer serve` sets PACER_DISCOVERY or runs inside the acceptance sandbox", () => {
  const rust = files(join(root, "crates"), /\.rs$/).filter(p => /\/tests\//.test(p));
  const offenders = rust.filter(path => {
    const rel = relative(root, path);
    const text = read(path);
    return /\.args\(\s*\[\s*"serve"/.test(text) && !/\.env\(\s*"PACER_DISCOVERY"\s*,\s*"off"|Sandbox::new/.test(text);
  }).map(path => relative(root, path));
  expect(offenders).toEqual([]);
});

test("the checks see the spawn shapes the harnesses use", () => {
  for (const shape of [
    'Bun.spawn([front!, "serve", "--port", String(port)], {})',
    'spawnPinned([front, "serve", "--port", String(port)], { env })',
    'spawnService([front, "serve"], {})',
    'launch(session, [...pacerArgv(session), "serve", "--port", "1"], "x.log")',
    'run([executable,"serve","--port","54321"],{})',
  ]) expect(SPAWN_SERVE.test(shape), shape).toBe(true);
  expect(SPAWN_SERVE.test('expect(help.out).toContain("serve")')).toBe(false);
  expect(SPAWN_SERVE.test('Bun.spawn([process.execPath, "src/cli.ts", "serve", "--internal"], {})')).toBe(false);
  expect(SCRIPT_SERVE.test("const text = fixturePlist(policy, binary)")).toBe(true);
  expect(SCRIPT_SERVE.test('const argv = [...pacerArgv(session), "serve", "--port", String(1)];')).toBe(true);
});

test("only an assignment of off says off: a comment or an on value does not", () => {
  expect(saysOff('env: { PACER_DISCOVERY: "off" }')).toBe(true);
  expect(saysOff("env.PACER_DISCOVERY = 'off';")).toBe(true);
  expect(saysOff('["PACER_DISCOVERY", "off"]')).toBe(true);
  expect(saysOff("seedDiscoveryOff(home);")).toBe(true);
  expect(saysOff('// PACER_DISCOVERY: "off" is set elsewhere')).toBe(false);
  expect(saysOff('/* PACER_DISCOVERY: "off" */ const a = 1;')).toBe(false);
  expect(saysOff('env: { PACER_DISCOVERY: "on" }')).toBe(false);
  expect(saysOff('import { seedDiscoveryOff } from "./discovery-off";')).toBe(false);
  expect(saysOff("const note = 'PACER_DISCOVERY';")).toBe(false);
});

test("a guarded file with only a comment, or an on value, is an offender", () => {
  const offends = (text: string) => SPAWN_SERVE.test(stripComments(text)) && !saysOff(text);
  const spawn = 'spawnPinned([front, "serve", "--port", "1"], { env });';
  expect(offends(`// PACER_DISCOVERY: "off"\n${spawn}`)).toBe(true);
  expect(offends(`const env = { PACER_DISCOVERY: "on" };\n${spawn}`)).toBe(true);
  expect(offends(`const env = { PACER_DISCOVERY: "off" };\n${spawn}`)).toBe(false);
});

test("allowlisted spawn sites exist, and only those lines are exempt", () => {
  for (const [path, sites] of Object.entries(ALLOWED)) {
    const text = read(join(root, path));
    for (const { site } of sites) expect(text.split("\n").some(line => site.test(line)), `${path} ${site}`).toBe(true);
  }
});
