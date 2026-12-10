import { closedPort } from "./child-env";
import { afterEach, expect, test } from "bun:test";
import { appendFileSync, chmodSync, existsSync, mkdirSync, readFileSync, readdirSync, rmSync, statSync, symlinkSync, utimesSync, writeFileSync } from "node:fs";
import { userInfo } from "node:os";
import { join, resolve } from "node:path";
import { writeRelease } from "../scripts/release/build";
import { type Platform, assetFile } from "../src/update/manifest";
import { tmpDir } from "./helpers";

const ROOT = resolve(import.meta.dir, "..");
const INSTALL_SH = join(ROOT, "install.sh");
const SHELL = Bun.which("dash") ?? "/bin/sh";
const MAC: Platform = { os: "darwin", arch: "arm64" };
const servers: ReturnType<typeof Bun.serve>[] = [];
afterEach(() => {
  for (const s of servers.splice(0)) s.stop(true);
});

const body = (v: string, p: Platform) => `#!/bin/sh\n# ${p.os}-${p.arch}\necho "pacer ${v}"\n`;

function release(root: string, version: string, platforms: Platform[] = [MAC]): void {
  const dir = join(root, version);
  mkdirSync(dir, { recursive: true });
  for (const p of platforms) {
    const f = join(dir, assetFile(p));
    writeFileSync(f, body(version, p));
    chmodSync(f, 0o755);
  }
  writeRelease(root, version, platforms);
}

/** A PATH dir whose uname/sysctl pretend to be another machine. */
function fakeBin(s: string, m: string, translated = "0"): string {
  const d = join(tmpDir(), "fakebin");
  mkdirSync(d);
  writeFileSync(join(d, "uname"), `#!/bin/sh\ncase "$1" in\n  -m) echo "${m}" ;;\n  *) echo "${s}" ;;\nesac\n`);
  writeFileSync(join(d, "sysctl"), `#!/bin/sh\necho "${translated}"\n`);
  chmodSync(join(d, "uname"), 0o755);
  chmodSync(join(d, "sysctl"), 0o755);
  addStubs(d);
  return d;
}

/**
 * Recording stand-ins for every tool that could reach the real machine: the service managers,
 * the keychain and code signing. Each appends its argv to $STUB_LOG. `security` lists a signing
 * identity only when STUB_IDENTITY=1. The same directory is handed to the installer as its
 * tools dir, so the macOS signing path also lands here.
 */
function addStubs(d: string): void {
  for (const tool of ["launchctl", "systemctl", "codesign"]) {
    writeFileSync(join(d, tool), `#!/bin/sh\necho "${tool} $*" >> "\${STUB_LOG:-/dev/null}"\n`, { mode: 0o755 });
  }
  writeFileSync(join(d, "security"), `#!/bin/sh
echo "security $*" >> "\${STUB_LOG:-/dev/null}"
if [ "\${STUB_IDENTITY:-0}" = 1 ]; then
  echo '  1) 0123456789ABCDEF0123456789ABCDEF01234567 "pacer local code signing"'
fi
`, { mode: 0o755 });
  // Write firewall: any mutation aimed at the real install (the app, the real home's bin, ~/.pacer
  // or the LaunchAgents dir) is logged and refused, so a broken guard cannot damage the machine.
  for (const tool of ["mkdir", "mktemp", "cp", "mv", "rm", "chmod", "ln"]) {
    const real = Bun.which(tool);
    if (!real) continue;
    writeFileSync(join(d, tool), `#!/bin/sh
for a do
  la=$(printf '%s' "$a" | tr '[:upper:]' '[:lower:]')
  case $la in
    */../*|*/./*|*/..|/applications/pacer.app*|"$LREAL_HOME"/.local/bin*|"$LREAL_HOME"/.pacer*|"$LREAL_HOME"/library/launchagents*)
      echo "BLOCKED ${tool} $*" >> "\${FIREWALL_LOG:-/dev/null}"; exit 99 ;;
  esac
done
exec ${real} "$@"
`, { mode: 0o755 });
  }
}

const REAL_HOME = userInfo().homedir;

async function runInstall(env: Record<string, string>, bin: string | null = fakeBin("Darwin", "arm64"), args: string[] = [], cwd?: string) {
  const PATH = bin ? `${bin}:${process.env.PATH ?? "/usr/bin:/bin"}` : (process.env.PATH ?? "/usr/bin:/bin");
  const e = { HOME: tmpDir(), PACER_HOME: join(tmpDir(), ".pacer"), TMPDIR: tmpDir(), PATH, REAL_HOME, LREAL_HOME: REAL_HOME.toLowerCase(), ...env, PACER_PORT: String(closedPort()) };
  const p = Bun.spawn([SHELL, INSTALL_SH, ...args], { env: e, cwd, timeout: 60000, killSignal: "SIGKILL", stdout: "pipe", stderr: "pipe" });
  const [out, err, code] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text(), p.exited]);
  return { code, out, err };
}

test("installs the latest release from a file:// base into PACER_INSTALL_DIR", async () => {
  const root = tmpDir();
  release(root, "0.1.0");
  release(root, "0.2.0");
  const dir = join(tmpDir(), "bin");
  const r = await runInstall({ PACER_RELEASE_BASE: `file://${root}/`, PACER_INSTALL_DIR: dir });
  expect(r.err).toBe("");
  expect(r.code).toBe(0);
  expect(readFileSync(join(dir, "pacer"), "utf8")).toBe(body("0.2.0", MAC));
  expect(r.out).toContain(`installed: pacer 0.2.0 (${dir}/pacer)`);
  expect(r.out).toContain("pacer init");
  expect(r.out).toContain("connect agents after asking");
  expect(r.out).not.toContain("pacer install <planner>");
  expect(readdirSync(dir)).toEqual(["pacer"]);
});

test("defaults to $HOME/.local/bin and explains how to add it to PATH", async () => {
  const root = tmpDir();
  release(root, "0.2.0");
  const home = tmpDir();
  const r = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, HOME: home });
  expect(r.code).toBe(0);
  expect(readFileSync(join(home, ".local", "bin", "pacer"), "utf8")).toBe(body("0.2.0", MAC));
  expect(r.out).toContain(`${home}/.local/bin is not on your PATH`);
});

test("PACER_INSTALL_VERSION picks a version, accepts a leading v and rejects junk", async () => {
  const root = tmpDir();
  release(root, "0.1.0");
  release(root, "0.2.0");
  const dir = join(tmpDir(), "bin");
  const r = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: dir, PACER_INSTALL_VERSION: "v0.1.0" });
  expect(r.code).toBe(0);
  expect(readFileSync(join(dir, "pacer"), "utf8")).toBe(body("0.1.0", MAC));
  const bad = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: dir, PACER_INSTALL_VERSION: "../0.1.0" });
  expect(bad.code).toBe(1);
  expect(bad.err).toContain("invalid version: ../0.1.0");
});

for (const version of ["0.2.3+g135e83f", "0.2.3-rc.1", "0.2.3-rc.1+g135e83f.dirty"]) {
  for (const explicit of [false, true]) {
    test(`installs SemVer ${version} from ${explicit ? "PACER_INSTALL_VERSION" : "latest.json"}`, async () => {
      const root = tmpDir();
      release(root, version);
      const dir = join(tmpDir(), "bin");
      const r = await runInstall({
        PACER_RELEASE_BASE: `file://${root}`,
        PACER_INSTALL_DIR: dir,
        ...(explicit ? { PACER_INSTALL_VERSION: `v${version}` } : {}),
      });
      expect(r.err).toBe("");
      expect(r.code).toBe(0);
      expect(readFileSync(join(dir, "pacer"), "utf8")).toBe(body(version, MAC));
      expect(r.out).toContain(`installed: pacer ${version} (${dir}/pacer)`);
    });
  }
}

test("checksum mismatch installs nothing and leaves an existing pacer alone", async () => {
  const root = tmpDir();
  release(root, "0.2.0");
  appendFileSync(join(root, "0.2.0", "pacer-darwin-arm64"), "# tampered\n");
  const dir = join(tmpDir(), "bin");
  mkdirSync(dir);
  writeFileSync(join(dir, "pacer"), "old");
  const r = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: dir });
  expect(r.code).toBe(1);
  expect(r.err).toContain("checksum mismatch for pacer-darwin-arm64");
  expect(r.err).toContain("nothing was installed");
  expect(readFileSync(join(dir, "pacer"), "utf8")).toBe("old");
  expect(readdirSync(dir)).toEqual(["pacer"]);
});

test("staged binary must run and report the requested version before replacing the installed binary", async () => {
  const root = tmpDir();
  const dir = join(tmpDir(), "bin");
  release(root, "0.2.0");
  writeFileSync(join(root, "0.2.0", "pacer-darwin-arm64"), "#!/bin/sh\necho 'pacer 9.9.9'\n");
  chmodSync(join(root, "0.2.0", "pacer-darwin-arm64"), 0o755);
  writeRelease(root, "0.2.0", [MAC]);
  mkdirSync(dir);
  writeFileSync(join(dir, "pacer"), "old binary\n");
  const r = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: dir });
  expect(r.code).toBe(1);
  expect(r.err).toContain("expected 'pacer 0.2.0'");
  expect(readFileSync(join(dir, "pacer"), "utf8")).toBe("old binary\n");
  expect(readdirSync(dir)).toEqual(["pacer"]);
});

test("installer rejects bases with query or fragment components", async () => {
  for (const base of ["file:///tmp/release?x=1", "https://example.com/releases#latest"]) {
    const r = await runInstall({ PACER_RELEASE_BASE: base });
    expect(r.code).toBe(1);
    expect(r.err).toContain("must not contain ? or #");
  }
});

test("downloader arguments bound redirects and forbid unsafe schemes", () => {
  const script = readFileSync(INSTALL_SH, "utf8");
  expect(script).toContain("curl --proto '=https,http,file' --proto-redir '=https' --max-redirs 5 -fsSL");
  expect(script).toContain("wget --max-redirect=0");
});

test("insecure base is refused", async () => {
  const http = await runInstall({ PACER_RELEASE_BASE: "http://example.com/pacer" });
  expect(http.code).toBe(1);
  expect(http.err).toContain("must start with https://");
});

test("unsupported OS or CPU is reported", async () => {
  const root = tmpDir();
  release(root, "0.2.0");
  const os = await runInstall({ PACER_RELEASE_BASE: `file://${root}` }, fakeBin("FreeBSD", "amd64"));
  expect(os.code).toBe(1);
  expect(os.err).toContain("unsupported OS: FreeBSD");
  const cpu = await runInstall({ PACER_RELEASE_BASE: `file://${root}` }, fakeBin("Linux", "riscv64"));
  expect(cpu.code).toBe(1);
  expect(cpu.err).toContain("unsupported CPU: riscv64");
});

test("Rosetta shells get the arm64 build; Linux aarch64 maps to linux-arm64", async () => {
  const all: Platform[] = [MAC, { os: "darwin", arch: "x64" }, { os: "linux", arch: "arm64" }];
  const root = tmpDir();
  release(root, "0.2.0", all);
  const d1 = join(tmpDir(), "bin");
  const rosetta = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: d1 }, fakeBin("Darwin", "x86_64", "1"));
  expect(rosetta.code).toBe(0);
  expect(readFileSync(join(d1, "pacer"), "utf8")).toBe(body("0.2.0", MAC));
  const d2 = join(tmpDir(), "bin");
  const intel = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: d2 }, fakeBin("Darwin", "x86_64", "0"));
  expect(readFileSync(join(d2, "pacer"), "utf8")).toBe(body("0.2.0", { os: "darwin", arch: "x64" }));
  expect(intel.code).toBe(0);
  const d3 = join(tmpDir(), "bin");
  const linux = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: d3 }, fakeBin("Linux", "aarch64"));
  expect(linux.code).toBe(0);
  expect(readFileSync(join(d3, "pacer"), "utf8")).toBe(body("0.2.0", { os: "linux", arch: "arm64" }));
});

test("a release without a build for this platform says so", async () => {
  const root = tmpDir();
  release(root, "0.2.0", [MAC]);
  const r = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: join(tmpDir(), "bin") }, fakeBin("Linux", "x86_64"));
  expect(r.code).toBe(1);
  expect(r.err).toContain("release 0.2.0 has no build for linux-x64");
});

test.skipIf(!Bun.which("curl"))("downloads over loopback http with curl", async () => {
  const root = tmpDir();
  release(root, "0.2.0");
  const server = Bun.serve({
    port: 0,
    hostname: "127.0.0.1",
    fetch: async (req) => {
      const f = Bun.file(join(root, decodeURIComponent(new URL(req.url).pathname)));
      return (await f.exists()) ? new Response(f) : new Response("not found", { status: 404 });
    },
  });
  servers.push(server);
  const dir = join(tmpDir(), "bin");
  const r = await runInstall({ PACER_RELEASE_BASE: String(server.url), PACER_INSTALL_DIR: dir });
  expect(r.err).toBe("");
  expect(r.code).toBe(0);
  expect(readFileSync(join(dir, "pacer"), "utf8")).toBe(body("0.2.0", MAC));
});

test.skipIf(!Bun.which("shellcheck"))("install.sh passes shellcheck as POSIX sh", () => {
  const r = Bun.spawnSync(["shellcheck", "-s", "sh", INSTALL_SH]);
  expect(r.stdout.toString()).toBe("");
  expect(r.exitCode).toBe(0);
});

test("installer defaults to GitHub latest and versioned asset URLs", async () => {
  const root = tmpDir();
  release(root, "0.2.0");
  const bin = fakeBin("Darwin", "arm64");
  const log = join(tmpDir(), "urls");
  writeFileSync(join(bin, "curl"), `#!/bin/sh
url= dest=
while [ "$#" -gt 0 ]; do
  case $1 in https://*) url=$1 ;; -o) shift; dest=$1 ;; esac
  shift
done
printf '%s\\n' "$url" >> "$DOWNLOAD_LOG"
case $url in
  https://github.com/lamtuanvu/pacer/releases/latest/download/latest.json) cp "$RELEASE_FIXTURE/latest.json" "$dest" ;;
  https://github.com/lamtuanvu/pacer/releases/download/v0.2.0/*) cp "$RELEASE_FIXTURE/0.2.0/\${url##*/}" "$dest" ;;
  *) exit 1 ;;
esac
`);
  chmodSync(join(bin, "curl"), 0o755);
  const dir = join(tmpDir(), "bin");
  const r = await runInstall({ RELEASE_FIXTURE: root, DOWNLOAD_LOG: log, PACER_INSTALL_DIR: dir }, bin);
  expect(r.err).toBe("");
  expect(r.code).toBe(0);
  expect(readFileSync(log, "utf8").trim().split("\n")).toEqual([
    "https://github.com/lamtuanvu/pacer/releases/latest/download/latest.json",
    "https://github.com/lamtuanvu/pacer/releases/download/v0.2.0/SHA256SUMS",
    "https://github.com/lamtuanvu/pacer/releases/download/v0.2.0/pacer-darwin-arm64",
  ]);
  expect(readFileSync(join(dir, "pacer"), "utf8")).toBe(body("0.2.0", MAC));
});

test.skipIf(!Bun.which("curl"))("curl refuses an HTTP redirect before requesting its target", async () => {
  let requests = 0;
  const server = Bun.serve({ port: 0, hostname: "127.0.0.1", fetch(req) {
    if (new URL(req.url).pathname === "/latest.json") return new Response(null, { status: 302, headers: { location: new URL("/target", req.url).href } });
    requests++;
    return new Response("unsafe");
  } });
  servers.push(server);
  const r = await runInstall({ PACER_RELEASE_BASE: String(server.url) });
  expect(r.code).toBe(1);
  expect(r.err).toContain("download failed");
  expect(requests).toBe(0);
});

test("wget follows only HTTPS redirects and bounds the hop count", async () => {
  const root = tmpDir();
  release(root, "0.2.0");
  const bin = fakeBin("Darwin", "arm64");
  for (const tool of ["mktemp", "sed", "tr", "head", "cp", "mkdir", "awk", "chmod", "mv", "rm", "cut", "shasum", "id", "dscl", "getent", "sleep", "kill"]) {
    const path = Bun.which(tool);
    if (!path && ["dscl", "getent", "kill"].includes(tool)) continue;
    if (!path) throw new Error(`missing test utility ${tool}`);
    if (existsSync(join(bin, tool))) continue;
    symlinkSync(path, join(bin, tool));
  }
  writeFileSync(join(bin, "wget"), `#!/bin/sh
url= dest=
while [ "$#" -gt 0 ]; do
  case $1 in https://*) url=$1 ;; -O) shift; dest=$1 ;; esac
  shift
done
printf '%s\\n' "$url" >> "$DOWNLOAD_LOG"
case $REDIRECT_MODE in
  unsafe) printf '  HTTP/1.1 302 Found\\n  Location: http://unsafe.example/file\\n' >&2; exit 8 ;;
  loop) printf '  HTTP/1.1 302 Found\\n  Location: https://assets.example/loop\\n' >&2; exit 8 ;;
esac
case $url in
  https://github.com/*) printf '  HTTP/1.1 302 Found\\n  Location: https://assets.example/%s\\n' "\${url##*/}" >&2; exit 8 ;;
  https://assets.example/latest.json) cp "$RELEASE_FIXTURE/latest.json" "$dest" ;;
  https://assets.example/*) cp "$RELEASE_FIXTURE/0.2.0/\${url##*/}" "$dest" ;;
  *) exit 1 ;;
esac
`);
  chmodSync(join(bin, "wget"), 0o755);
  for (const mode of ["safe", "unsafe", "loop"]) {
    const log = join(tmpDir(), "urls");
    const dir = join(tmpDir(), "bin");
    const r = await runInstall({ PATH: bin, REDIRECT_MODE: mode, RELEASE_FIXTURE: root, DOWNLOAD_LOG: log, PACER_INSTALL_DIR: dir }, bin);
    const urls = readFileSync(log, "utf8").trim().split("\n");
    if (mode === "safe") {
      expect(r.err).toBe("");
      expect(r.code).toBe(0);
      expect(urls).toHaveLength(6);
      expect(urls[1]).toBe("https://assets.example/latest.json");
      expect(readFileSync(join(dir, "pacer"), "utf8")).toBe(body("0.2.0", MAC));
    } else {
      expect(r.code).toBe(1);
      expect(r.err).toContain(mode === "unsafe" ? "redirect must target https://" : "redirect limit (5) exceeded");
      expect(urls).toHaveLength(mode === "unsafe" ? 1 : 6);
    }
  }
});


/** A fake `pacer` that records `service install` and never touches a service manager. */
const serviceBody = (v: string) => `#!/bin/sh
case "$1" in
  --version) echo "pacer ${v}" ;;
  service) echo "$*" >> "$SERVICE_MARK" ;;
esac
`;

test("a leftover pacer-core is neither read, run, changed nor removed", async () => {
  const root = tmpDir(), dir = join(tmpDir(), "bin"), mark = join(tmpDir(), "ran");
  release(root, "0.8.0");
  mkdirSync(dir);
  const core = join(dir, "pacer-core");
  writeFileSync(core, `#!/bin/sh\necho ran >> ${mark}\n`, { mode: 0o755 });
  const when = new Date("2026-01-02T03:04:05Z");
  utimesSync(core, when, when);
  const before = readFileSync(core, "utf8");
  const r = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: dir });
  expect(r.code).toBe(0);
  expect(readFileSync(core, "utf8")).toBe(before);
  expect(statSync(core).mtimeMs).toBe(when.getTime());
  expect(existsSync(mark)).toBe(false);
  expect(readdirSync(dir).sort()).toEqual(["pacer", "pacer-core"]);
});

test("a release that still lists pacer-core does not make the installer fetch it", async () => {
  const root = tmpDir(), dir = join(tmpDir(), "bin");
  release(root, "0.8.0");
  appendFileSync(join(root, "0.8.0", "SHA256SUMS"), `${"a".repeat(64)}  pacer-core-darwin-arm64\n`);
  const r = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: dir });
  expect(r.code).toBe(0);
  expect(readdirSync(dir)).toEqual(["pacer"]);
});

test("a second run with a newer version replaces the binary in one step and leaves no staging file", async () => {
  const root = tmpDir(), dir = join(tmpDir(), "bin");
  release(root, "0.1.0");
  release(root, "0.2.0");
  const first = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: dir, PACER_INSTALL_VERSION: "0.1.0" });
  expect(first.code).toBe(0);
  const inode = statSync(join(dir, "pacer")).ino;
  const second = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: dir });
  expect(second.code).toBe(0);
  expect(readFileSync(join(dir, "pacer"), "utf8")).toBe(body("0.2.0", MAC));
  expect(statSync(join(dir, "pacer")).ino).not.toBe(inode); // a rename, not an in-place rewrite
  expect(readdirSync(dir)).toEqual(["pacer"]);
});

test("the installer no longer carries any core-pair or rollback code", () => {
  const script = readFileSync(INSTALL_SH, "utf8");
  expect(script).not.toMatch(/core_(stage|backup|installed|expected)|rollback/);
  expect(script).not.toContain("pacer-core-");
});

test("an https base is served by a fake curl; a bad hash and a missing asset install nothing", async () => {
  const root = tmpDir();
  release(root, "0.2.0");
  const bin = fakeBin("Darwin", "arm64");
  const log = join(tmpDir(), "urls");
  writeFileSync(join(bin, "curl"), `#!/bin/sh
url= dest=
while [ "$#" -gt 0 ]; do
  case $1 in https://*) url=$1 ;; -o) shift; dest=$1 ;; esac
  shift
done
printf '%s\\n' "$url" >> "$DOWNLOAD_LOG"
case $url in
  https://feed.invalid/pacer/latest.json) cp "$RELEASE_FIXTURE/latest.json" "$dest" ;;
  https://feed.invalid/pacer/0.2.0/*) cp "$RELEASE_FIXTURE/0.2.0/\${url##*/}" "$dest" || exit 22 ;;
  *) exit 22 ;;
esac
`, { mode: 0o755 });
  const env = { RELEASE_FIXTURE: root, DOWNLOAD_LOG: log, PACER_RELEASE_BASE: "https://feed.invalid/pacer" };
  const okDir = join(tmpDir(), "bin");
  const ok = await runInstall({ ...env, PACER_INSTALL_DIR: okDir }, bin);
  expect(ok.err).toBe("");
  expect(ok.code).toBe(0);
  expect(readFileSync(join(okDir, "pacer"), "utf8")).toBe(body("0.2.0", MAC));
  expect(readFileSync(log, "utf8")).not.toContain("pacer-core");

  appendFileSync(join(root, "0.2.0", "pacer-darwin-arm64"), "# tampered\n");
  const badDir = join(tmpDir(), "bin");
  const bad = await runInstall({ ...env, PACER_INSTALL_DIR: badDir }, bin);
  expect(bad.code).toBe(1);
  expect(bad.err).toContain("checksum mismatch");
  expect(existsSync(badDir)).toBe(false);

  rmSync(join(root, "0.2.0", "pacer-darwin-arm64"));
  const missingDir = join(tmpDir(), "bin");
  const missing = await runInstall({ ...env, PACER_INSTALL_DIR: missingDir }, bin);
  expect(missing.code).toBe(1);
  expect(existsSync(missingDir)).toBe(false);
});

test("an http://example.com base fails with nothing installed", async () => {
  const dir = join(tmpDir(), "bin");
  const r = await runInstall({ PACER_RELEASE_BASE: "http://example.com/releases", PACER_INSTALL_DIR: dir });
  expect(r.code).toBe(1);
  expect(existsSync(dir)).toBe(false);
});

test("a temp-HOME run installs under that HOME and writes nothing to the real install", async () => {
  const root = tmpDir(), home = tmpDir(), flog = join(tmpDir(), "firewall"), slog = join(tmpDir(), "stubs");
  release(root, "0.2.0");
  const watched = [join(REAL_HOME, ".local/bin/pacer"), join(REAL_HOME, ".local/bin/pacer-core"), join(REAL_HOME, ".pacer"), join(REAL_HOME, "Library/LaunchAgents/com.pacer.serve.plist"), "/Applications/pacer.app"];
  const snap = () => watched.map((w) => { try { const st = statSync(w); return `${w} ${st.mtimeMs} ${st.size}`; } catch { return `${w} absent`; } });
  const before = snap();
  const r = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, HOME: home, STUB_LOG: slog, FIREWALL_LOG: flog, STUB_IDENTITY: "1" });
  expect(r.err).toBe("");
  expect(r.code).toBe(0);
  expect(readFileSync(join(home, ".local", "bin", "pacer"), "utf8")).toBe(body("0.2.0", MAC));
  expect(snap()).toEqual(before);
  expect(existsSync(flog)).toBe(false); // no mutation was even aimed at a real path
  // the installer never signs: no keychain or signing tool was called at all
  expect(existsSync(slog)).toBe(false);
  expect(r.out).toContain("did not verify a signature");
});

test("from a temp HOME the installer refuses a destination inside the real install or the desktop app", async () => {
  const root = tmpDir();
  release(root, "0.2.0");
  const probes = [
    join(REAL_HOME, ".local/bin", `.probe-${Date.now()}`),
    join(REAL_HOME, ".pacer", `.probe-${Date.now()}`),
    `/Applications/pacer.app/Contents/Resources/.probe-${Date.now()}`,
  ];
  for (const dir of probes) {
    const flog = join(tmpDir(), "firewall");
    const r = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: dir, FIREWALL_LOG: flog });
    expect(r.code).toBe(1);
    expect(r.err).toMatch(/Nothing was installed/);
    expect(existsSync(flog)).toBe(false);
    expect(existsSync(dir)).toBe(false);
  }
  const home = tmpDir(), flog = join(tmpDir(), "firewall");
  const viaHome = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, HOME: home, PACER_HOME: join(REAL_HOME, ".pacer"), FIREWALL_LOG: flog });
  expect(viaHome.code).toBe(1);
  expect(viaHome.err).toContain("PACER_HOME");
  expect(existsSync(join(home, ".local"))).toBe(false);
});

test("--service is refused from a temp HOME and never reaches a service manager", async () => {
  const root = tmpDir(), dir = join(tmpDir(), "bin"), slog = join(tmpDir(), "stubs"), mark = join(tmpDir(), "svc");
  release(root, "0.2.0");
  writeFileSync(join(root, "0.2.0", "pacer-darwin-arm64"), serviceBody("0.2.0"), { mode: 0o755 });
  writeRelease(root, "0.2.0", [MAC]);
  const r = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: dir, STUB_LOG: slog, SERVICE_MARK: mark }, fakeBin("Darwin", "arm64"), ["--service"]);
  expect(r.code).toBe(1);
  expect(r.err).toContain("--service");
  expect(existsSync(dir)).toBe(false);
  expect(existsSync(mark)).toBe(false);
  expect(existsSync(slog)).toBe(false);
});

test("--service runs `pacer service install` from the installed binary when HOME is the account's own", async () => {
  const root = tmpDir(), dir = join(tmpDir(), "bin"), slog = join(tmpDir(), "stubs"), mark = join(tmpDir(), "svc"), flog = join(tmpDir(), "firewall");
  release(root, "0.2.0");
  writeFileSync(join(root, "0.2.0", "pacer-darwin-arm64"), serviceBody("0.2.0"), { mode: 0o755 });
  writeRelease(root, "0.2.0", [MAC]);
  const r = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: dir, HOME: REAL_HOME, PACER_HOME: join(REAL_HOME, ".pacer"), STUB_LOG: slog, SERVICE_MARK: mark, FIREWALL_LOG: flog }, fakeBin("Darwin", "arm64"), ["--service"]);
  expect(r.err).toBe("");
  expect(r.code).toBe(0);
  expect(readFileSync(mark, "utf8").trim()).toBe("service install");
  expect(existsSync(flog)).toBe(false);
  expect(existsSync(slog) ? readFileSync(slog, "utf8") : "").not.toMatch(/launchctl|systemctl/); // the fake pacer never called a manager
});

test("an unknown option exits 2 without installing", async () => {
  const r = await runInstall({ PACER_RELEASE_BASE: "file:///nonexistent", PACER_INSTALL_DIR: join(tmpDir(), "bin") }, undefined, ["--bogus"]);
  expect(r.code).toBe(2);
  expect(r.err).toContain("unknown option: --bogus");
});

const NIGHTLY = "0.3.0-nightly.202611170000";
/** Stable 0.2.0 in latest.json and a newer nightly in cli-nightly.json. */
function channelRoot(): string {
  const root = tmpDir();
  release(root, "0.2.0");
  release(root, NIGHTLY);
  writeFileSync(join(root, "latest.json"), `${JSON.stringify({ version: "0.2.0" })}\n`);
  writeFileSync(join(root, "cli-nightly.json"), `${JSON.stringify({ version: NIGHTLY })}\n`);
  return root;
}

test("PACER_INSTALL_CHANNEL=nightly installs the nightly from cli-nightly.json", async () => {
  const root = channelRoot(), dir = join(tmpDir(), "bin");
  const r = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: dir, PACER_INSTALL_CHANNEL: "nightly" });
  expect(r.err).toBe("");
  expect(r.code).toBe(0);
  expect(readFileSync(join(dir, "pacer"), "utf8")).toBe(body(NIGHTLY, MAC));
  expect(r.out).toContain(`installed: pacer ${NIGHTLY}`);
  // Stable stays the default, and explicit stable ignores the nightly feed.
  for (const channel of [undefined, "stable"]) {
    const s = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: dir, ...(channel ? { PACER_INSTALL_CHANNEL: channel } : {}) });
    expect(s.code).toBe(0);
    expect(readFileSync(join(dir, "pacer"), "utf8")).toBe(body("0.2.0", MAC));
  }
});

test("PACER_INSTALL_CHANNEL=nightly takes a stable release that is newer than the nightly", async () => {
  const root = channelRoot(), dir = join(tmpDir(), "bin");
  release(root, "0.3.0");
  const r = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: dir, PACER_INSTALL_CHANNEL: "nightly" });
  expect(r.code).toBe(0);
  expect(readFileSync(join(dir, "pacer"), "utf8")).toBe(body("0.3.0", MAC));
});

test("PACER_INSTALL_CHANNEL=nightly falls back to the other feed when one fails", async () => {
  const root = channelRoot(), dir = join(tmpDir(), "bin");
  writeFileSync(join(root, "cli-nightly.json"), `${JSON.stringify({ version: "0.2.1" })}\n`);
  const stable = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: dir, PACER_INSTALL_CHANNEL: "nightly" });
  expect(stable.code).toBe(0);
  expect(stable.err).toContain("warning: no valid nightly version in");
  expect(readFileSync(join(dir, "pacer"), "utf8")).toBe(body("0.2.0", MAC));
  writeFileSync(join(root, "cli-nightly.json"), `${JSON.stringify({ version: NIGHTLY })}\n`);
  writeFileSync(join(root, "latest.json"), "<html>");
  const nightly = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: dir, PACER_INSTALL_CHANNEL: "nightly" });
  expect(nightly.code).toBe(0);
  expect(nightly.err).toContain("warning: could not read a version from");
  expect(readFileSync(join(dir, "pacer"), "utf8")).toBe(body(NIGHTLY, MAC));
});

test("unknown channel exits 2", async () => {
  const root = channelRoot(), dir = join(tmpDir(), "bin");
  const r = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: dir, PACER_INSTALL_CHANNEL: "beta" });
  expect(r.code).toBe(2);
  expect(r.err).toContain("PACER_INSTALL_CHANNEL must be stable or nightly (got: beta)");
  expect(() => readdirSync(dir)).toThrow();
});

test("PACER_INSTALL_VERSION overrides the channel", async () => {
  const root = channelRoot(), dir = join(tmpDir(), "bin");
  rmSync(join(root, "cli-nightly.json"));
  const r = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: dir, PACER_INSTALL_CHANNEL: "nightly", PACER_INSTALL_VERSION: "0.2.0" });
  expect(r.err).toBe("");
  expect(r.code).toBe(0);
  expect(readFileSync(join(dir, "pacer"), "utf8")).toBe(body("0.2.0", MAC));
});

test("PACER_INSTALL_CHANNEL=nightly ignores a malformed stable version and installs the nightly", async () => {
  const root = channelRoot(), dir = join(tmpDir(), "bin");
  writeFileSync(join(root, "latest.json"), `${JSON.stringify({ version: "99.x" })}\n`);
  const r = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: dir, PACER_INSTALL_CHANNEL: "nightly" });
  expect(r.code).toBe(0);
  expect(r.err).toContain("warning: could not read a version from");
  expect(readFileSync(join(dir, "pacer"), "utf8")).toBe(body(NIGHTLY, MAC));
});

test("a '..' or '.' component in the install dir or PACER_HOME is refused before anything is created", async () => {
  const root = tmpDir();
  release(root, "0.2.0");
  const base = tmpDir();
  const shapes = [
    `${base}/nope/../../${REAL_HOME.replace(/^\//, "")}/.local/bin/.probe-${Date.now()}`,
    `${base}/nope/../../Applications/pacer.app/Contents/Resources/.probe-${Date.now()}`,
    `${base}/./bin`,
  ];
  for (const dir of shapes) {
    const flog = join(tmpDir(), "firewall");
    const r = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: dir, FIREWALL_LOG: flog });
    expect(r.code).toBe(1);
    expect(r.err).toContain("plain path");
    expect(existsSync(flog)).toBe(false);
    expect(existsSync(join(base, "nope"))).toBe(false);
  }
  const viaHome = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: join(tmpDir(), "bin"), PACER_HOME: `${base}/x/../../${REAL_HOME.replace(/^\//, "")}/.pacer` });
  expect(viaHome.code).toBe(1);
  expect(viaHome.err).toContain("PACER_HOME");
});

test("the test firewall itself refuses a '..' path aimed at the real install", () => {
  const bin = fakeBin("Linux", "x86_64");
  const probe = `${tmpDir()}/nope/../../${REAL_HOME.replace(/^\//, "")}/.local/bin/.probe`;
  const flog = join(tmpDir(), "firewall");
  const r = Bun.spawnSync([join(bin, "mkdir"), "-p", probe], { env: { PATH: process.env.PATH ?? "/usr/bin:/bin", REAL_HOME, LREAL_HOME: REAL_HOME.toLowerCase(), FIREWALL_LOG: flog } });
  expect(r.exitCode).toBe(99);
  expect(existsSync(probe)).toBe(false);
});

test("--service is refused when PACER_HOME is not the account's own .pacer", async () => {
  const root = tmpDir(), dir = join(tmpDir(), "bin"), mark = join(tmpDir(), "svc");
  release(root, "0.2.0");
  writeFileSync(join(root, "0.2.0", "pacer-darwin-arm64"), serviceBody("0.2.0"), { mode: 0o755 });
  writeRelease(root, "0.2.0", [MAC]);
  const r = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: dir, HOME: REAL_HOME, PACER_HOME: join(tmpDir(), ".pacer"), SERVICE_MARK: mark }, fakeBin("Darwin", "arm64"), ["--service"]);
  expect(r.code).toBe(1);
  expect(r.err).toContain("PACER_HOME");
  expect(existsSync(dir)).toBe(false);
  expect(existsSync(mark)).toBe(false);
});

test("a case-variant of the real install path is refused from a temp HOME", async () => {
  const root = tmpDir();
  release(root, "0.2.0");
  const dir = join(REAL_HOME, ".LOCAL/BIN", `.probe-${Date.now()}`);
  const r = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: dir, FIREWALL_LOG: join(tmpDir(), "firewall") });
  expect(r.code).toBe(1);
  expect(r.err).toMatch(/Nothing was installed/);
});

test("install.sh carries no signing, keychain or tool-dir seam and starts its programs without stdin", () => {
  const script = readFileSync(INSTALL_SH, "utf8");
  expect(script).not.toMatch(/codesign|find-identity|\/usr\/bin\/security|PACER_INSTALL_TOOLS_DIR|local code signing/);
  expect(script).toContain('"$stage" --version </dev/null');
  expect(script).toContain('service install </dev/null');
});

test("other tests that run install.sh can no longer reach the real keychain", () => {
  // install.sh has no signing code (above), so these callers cannot reach /usr/bin/security through it.
  for (const f of ["test/update-release-compiled.test.ts", "test/install-signin-delegation.test.ts"]) {
    const t = readFileSync(join(ROOT, f), "utf8");
    expect(t).toContain("install.sh");
  }
  expect(readFileSync(INSTALL_SH, "utf8")).not.toContain("security");
});

test("the live repair scenario expects one installed binary and a byte-identical leftover core", () => {
  const live = readFileSync(join(ROOT, "scripts/live/repair-pair.ts"), "utf8");
  expect(live).not.toContain("exact verified pair");
  expect(live).toContain("Shell installer changed a leftover pacer-core");
  expect(live).toContain("Shell installer requested a pacer-core");
});

test("the test firewall refuses a case variant of the real install path", () => {
  const bin = fakeBin("Linux", "x86_64");
  const probe = join(REAL_HOME, ".LOCAL/Bin", `.probe-${Date.now()}`);
  const flog = join(tmpDir(), "firewall");
  const r = Bun.spawnSync([join(bin, "mkdir"), "-p", probe], { env: { PATH: process.env.PATH ?? "/usr/bin:/bin", REAL_HOME, LREAL_HOME: REAL_HOME.toLowerCase(), FIREWALL_LOG: flog } });
  expect(r.exitCode).toBe(99);
  expect(readFileSync(flog, "utf8")).toContain("BLOCKED");
  expect(existsSync(probe)).toBe(false);
});

test("a dangling symlink in the missing part of the install path is refused", async () => {
  const root = tmpDir();
  release(root, "0.2.0");
  const base = tmpDir();
  const link = join(base, "link");
  symlinkSync(join(REAL_HOME, ".local/bin/.nonexistent-probe-target"), link); // dangling, aimed into the account
  for (const dir of [join(link, "sub"), link]) {
    const flog = join(tmpDir(), "firewall");
    const r = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: dir, FIREWALL_LOG: flog });
    expect(r.code).toBe(1);
    expect(r.err).toContain("symlink");
    expect(existsSync(flog)).toBe(false);
  }
  const viaHome = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: join(tmpDir(), "bin"), PACER_HOME: join(link, ".pacer") });
  expect(viaHome.code).toBe(1);
  expect(viaHome.err).toContain("symlink");
});

test("a relative install dir or PACER_HOME that does not exist yet neither hangs nor escapes the cwd", async () => {
  const root = tmpDir();
  release(root, "0.2.0");
  for (const dir of ["bin", "newrel/sub"]) {
    const cwd = tmpDir();
    const r = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: dir }, undefined, [], cwd);
    expect(r.code).toBe(0);
    expect(readFileSync(join(cwd, dir, "pacer"), "utf8")).toBe(body("0.2.0", MAC));
  }
  const cwd = tmpDir();
  const ph = await runInstall({ PACER_RELEASE_BASE: `file://${root}`, PACER_INSTALL_DIR: join(tmpDir(), "bin"), PACER_HOME: "newph" }, undefined, [], cwd);
  expect(ph.code).toBe(0);
});
