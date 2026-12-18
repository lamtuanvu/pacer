import { realpathSync } from "node:fs";
import { dirname, join } from "node:path";
import { isBundledExecutable } from "../install/bundle-identity";
import { refreshIntegrations, refreshStrategy } from "../commands/update-refresh";
import { restartAfterUpdate } from "../service";
import { restartAroundWork } from "../service/upgrade";
import type { Result } from "../commands/types";
import type { Ctx } from "../types";
import { ReleaseError } from "./errors";
import { type FetchFn, fetchBytes, fetchText, normalizeBase, releaseFetch } from "./fetch";
import { type Platform, hostPlatform, latestForChannel, parseManifest, parseSha256Sums, releaseUrl, sha256Hex } from "./manifest";
import { type UpdateChannel, updateChannel } from "./channel";
import { type SmokeFn, replaceBinary, replacePair, runVersion } from "./replace";
import { compareVersions, currentVersion, isVersion } from "./version";

export const UPDATE_USAGE = "usage: pacer update [--check [--json]] [--to <version>] [--base <url>] [--no-restart] [--no-reinstall] [--release-ownership [--force]]";

export interface UpdateOptions { check: boolean; json?: boolean; noRestart?: boolean; noReinstall?: boolean; to?: string; base?: string; releaseOwnership?: boolean; force?: boolean }

export interface UpdateDeps {
  progress?: (name: "Download" | "Verify" | "Replace" | "Refresh integrations" | "Restart", state: "running" | "passed" | "skipped", detail?: string) => void;
  env: Record<string, string | undefined>;
  fetch: FetchFn;
  execPath: string;
  standalone: boolean;
  version: string;
  platform: Platform | null;
  /** The `update_channel` that picks the release when `--to` is absent; stable when unset. */
  channel?: UpdateChannel;
  /** When set, a successful replace stamps setup-health.required under this home. */
  pacerHome?: string;
  smoke?: SmokeFn;
  refreshIntegrations?: (path: string) => Promise<string[]>;
  migrateStrategy?: () => string[];
  restartService?: (path: string, target?: string) => Promise<boolean | { restarted: boolean; warning?: string; summary?: string }>;
}

export function parseUpdateArgs(args: string[]): UpdateOptions | string {
  const o: UpdateOptions = { check: false };
  // --force is only meaningful alongside --release-ownership; standalone it stays an unknown argument.
  const releaseOwnership = args.includes("--release-ownership");
  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === "--json") { o.json = true;
    } else if (a === "--check") {
      o.check = true;
    } else if (a === "--no-restart") {
      o.noRestart = true;
    } else if (a === "--no-reinstall") {
      o.noReinstall = true;
    } else if (a === "--release-ownership") {
      o.releaseOwnership = true;
    } else if (a === "--force" && releaseOwnership) {
      o.force = true;
    } else if (a === "--to" || a === "--base") {
      const v = args[i + 1];
      if (v === undefined || v.startsWith("--")) return `pacer update: ${a} needs a value\n${UPDATE_USAGE}`;
      if (a === "--to") o.to = v.replace(/^v/, "");
      else o.base = v;
      i++;
    } else {
      return `pacer update: unknown argument "${a}"\n${UPDATE_USAGE}`;
    }
  }
  if (o.json && !o.check) return `pacer update: --json requires --check\n${UPDATE_USAGE}`;
  if (o.to !== undefined && !isVersion(o.to)) return `pacer update: invalid version "${o.to}" (expected MAJOR.MINOR.PATCH)`;
  // --check is read-only reporting; --release-ownership always mutates, so the two refuse to combine.
  if (o.releaseOwnership && o.check) return `pacer update: --check and --release-ownership cannot be combined\n${UPDATE_USAGE}`;
  return o;
}

export function defaultUpdateDeps(ctx: Ctx): UpdateDeps {
  return {
    env: ctx.env,
    pacerHome: ctx.pacerHome,
    fetch: releaseFetch,
    // The Rust front door execs this core. Refresh/update the public executable
    // it supplied, consistently with service and integration installation.
    execPath: ctx.env.PACER_BIN || process.execPath,
    standalone: Bun.isStandaloneExecutable,
    version: currentVersion(),
    platform: hostPlatform(),
    channel: updateChannel(ctx),
    refreshIntegrations: path => refreshIntegrations(ctx, path),
    migrateStrategy: () => refreshStrategy(ctx),
    restartService: async (path, target) => {
      try {
        const r = await restartAroundWork(ctx, () => restartAfterUpdate(ctx, path), { expectedVersion: target, prefix: version => `Updated to v${version}.` });
        return { restarted: r.restarted, ...(r.summary ? { summary: r.summary } : {}), ...(r.warning ? { warning: r.warning } : {}) };
      } catch (e) { return { restarted: false, warning: `could not restart pacer serve: ${(e as Error).message}` }; }
    },
  };
}

const ok = (out: string): Result => ({ code: 0, out, err: "" });
const fail = (code: number, msg: string): Result => ({ code, out: "", err: `pacer update: ${msg}` });

/** An installation that another installer updates; `pacer update` must not replace it. */
export interface UpdateManager { by: "desktop" | "homebrew" | "npm"; message: string }

export function installManager(d: Pick<UpdateDeps, "env" | "execPath" | "channel">): UpdateManager | undefined {
  if (d.env.PACER_INSTALL_METHOD === "npm") return {by: "npm", message: `pacer was installed with npm; update with: npm install -g @lamtuanvu/pacer@${d.channel === "nightly" ? "nightly" : "latest"}`};
  let real: string;
  try { real = realpathSync(d.execPath); } catch { return undefined; }
  const prefixes = [d.env.HOMEBREW_PREFIX, d.env.HOMEBREW_CELLAR].filter((p): p is string => !!p);
  if (real.includes("/Cellar/pacer/") || prefixes.some(p => {
    try { p = realpathSync(p); } catch { /* A configured prefix may not exist on this host. */ }
    return real.startsWith(`${p.replace(/\/+$/, "")}/`);
  })) {
    return {by: "homebrew", message: "pacer was installed with Homebrew; update with: brew upgrade pacer"};
  }
  // The desktop app updates its own bundled CLI with the complete app.
  if (isBundledExecutable(d.execPath) || /\.app\/Contents\/(MacOS|Resources)\/pacer$/.test(real)) {
    return {by: "desktop", message: "this executable belongs to the desktop app; use Settings → Updates in the desktop to update the complete app"};
  }
  return undefined;
}

export async function runUpdate(o: UpdateOptions, d: UpdateDeps): Promise<Result> {
  const migrationNote = () => {
    if (o.check || !d.migrateStrategy) return "";
    const lines = d.migrateStrategy(); return lines.length ? `\n${lines.join("\n")}` : "";
  };
  const hint = installManager(d)?.message;
  if (hint && !o.check) return fail(2, hint);
  // On nightly, a feed that failed while the other answered is reported, not fatal.
  let feedWarning = "";
  const checked = (out: string): Result => ok(out + (hint ? `\n${hint}` : "") + feedWarning);
  const raw = o.base ?? (d.env.PACER_RELEASE_BASE || undefined);
  let base: string | undefined;
  try {
    base = raw === undefined ? undefined : normalizeBase(raw);
  } catch (e) {
    return fail(2, (e as Error).message);
  }
  if (!o.check && !d.standalone) {
    return fail(2, "this pacer runs from source (bun src/cli.ts), not from an installed binary, so there is nothing to replace. Update the checkout instead (git pull, then bun run build), or install a release with install.sh");
  }
  const plat = d.platform;
  if (!plat) return fail(2, "this OS/CPU is not supported (release builds exist for darwin and linux on arm64 and x64)");
  try {
    if(!o.check) d.progress?.("Download","running");
    let target = o.to;
    if (target === undefined) {
      const found = await latestForChannel(d.channel ?? "stable", base, url => fetchText(d.fetch, url));
      target = found.latest;
      if (found.error !== undefined) feedWarning = `\nWARNING: ${found.error}`;
    }
    const cmp = compareVersions(target, d.version);
    if (!o.check && !o.to && cmp<=0) {
      d.progress?.("Download","passed");
      for(const name of ["Verify","Replace","Refresh integrations","Restart"] as const) d.progress?.(name,"skipped","Already up to date");
    }
    if (!o.to && cmp <= 0) return checked((cmp === 0 ? `pacer ${d.version} is up to date` : `pacer ${d.version} is up to date (latest release: ${target})`) + migrationNote());
    if (o.check && o.to && cmp === 0) return checked(`pacer ${d.version} is already installed`);
    const manifest = parseManifest(JSON.parse(await fetchText(d.fetch, releaseUrl(base, target, "manifest.json"))));
    if (manifest.version !== target) throw new ReleaseError(`manifest.json is for ${manifest.version}, not ${target}`);
    const asset = manifest.assets.find((a) => a.os === plat.os && a.arch === plat.arch);
    if (!asset) throw new ReleaseError(`release ${target} has no build for ${plat.os}-${plat.arch}`);
    if (o.check) {
      return checked(cmp > 0
        ? `update available: ${d.version} -> ${target}${hint ? "" : `\nrun: pacer update${o.to ? ` --to ${target}` : ""}`}`
        : `${target} is older than the installed ${d.version}${hint ? "" : `; run pacer update --to ${target} to downgrade`}`);
    }
    const sums = parseSha256Sums(await fetchText(d.fetch, releaseUrl(base, target, "SHA256SUMS")));
    const downloads: { target: string; bytes: Uint8Array }[] = [];
    const realTarget = realpathSync(d.execPath);
    const installDir = dirname(realTarget);
    type ManifestBinary = { file: string; sha256: string; size: number; installAs: string };
    const extras: ManifestBinary[] = [
      ...(asset.companions ?? []).map(c => ({ file: c.file, sha256: c.sha256, size: c.size, installAs: "pacer-core" })),
      ...(asset.nativePlugins ?? []).map(p => ({ file: p.file, sha256: p.sha256, size: p.size, installAs: p.name })),
    ];
    for (const item of [{ file: asset.file, sha256: asset.sha256, size: asset.size, installAs: "" }, ...extras]) {
      if (sums.get(item.file) !== item.sha256) throw new ReleaseError(`SHA256SUMS and manifest.json disagree about ${item.file}; refusing to install`);
      const bytes = await fetchBytes(d.fetch, releaseUrl(base, target, item.file), item.size);
      const got = sha256Hex(bytes);
      if (got !== item.sha256 || bytes.length !== item.size) {
        throw new ReleaseError(`checksum mismatch for ${item.file} (expected ${item.sha256}, got ${got}); nothing was changed`);
      }
      downloads.push({ target: item.installAs ? join(installDir, item.installAs) : realTarget, bytes });
    }
    d.progress?.("Download","passed");
    d.progress?.("Verify","running");
    d.progress?.("Verify","passed");
    d.progress?.("Replace","running");
    const r = extras.length
      ? await replacePair({ target: realTarget, bytes: downloads[0].bytes, companions: downloads.slice(1), version: target, smoke: d.smoke ?? runVersion })
      : await replaceBinary(d.execPath, downloads[0].bytes, target, d.smoke ?? runVersion);
    d.progress?.("Replace","passed");
    try {
      const { markSetupHealthRequired } = await import("../install/setup-health-store");
      // Force Checking setup on the next connect after a binary generation change.
      if (d.pacerHome) markSetupHealthRequired({ pacerHome: d.pacerHome });
    } catch { /* Health stamp is best-effort; update already succeeded. */ }
    d.progress?.("Refresh integrations","running");
    let refreshNote = "";
    if (!o.noReinstall && d.refreshIntegrations) {
      try {
        const lines = await d.refreshIntegrations(r.path);
        if (lines.length) refreshNote = "\n" + lines.join("\n");
      } catch (e) { refreshNote = `\nWARNING: could not refresh integrations: ${(e as Error).message}`; }
    }
    refreshNote += migrationNote();
    d.progress?.("Refresh integrations",o.noReinstall ? "skipped" : "passed");
    let serviceNote = "";
    d.progress?.("Restart",o.noRestart || !d.restartService ? "skipped" : "running",target);
    if (!o.noRestart && d.restartService) {
      try { const result = await d.restartService(r.path, target);
        if(!(typeof result === "boolean" ? result : result.restarted)) d.progress?.("Restart","skipped","Service was not restarted");
        if (typeof result === "boolean") { if (result) serviceNote = "\nrestarted pacer serve"; }
        else serviceNote = (result.restarted ? "\nrestarted pacer serve" : "") + (result.summary ? `\n${result.summary}` : "") + (result.warning ? `\nWARNING: ${result.warning}` : "");
      }

      catch (e) { d.progress?.("Restart","skipped",String(e)); serviceNote = `\nWARNING: could not restart pacer serve: ${(e as Error).message}`; }
    }
    return ok([`updated pacer ${d.version} -> ${target}`, `binary: ${r.path}`, `previous binary: ${r.backup}`].join("\n") + refreshNote + serviceNote + feedWarning);
  } catch (e) {
    if (e instanceof SyntaxError) return fail(1, `release metadata is not valid JSON (${e.message})`);
    return fail(1, (e as Error).message);
  }
}
