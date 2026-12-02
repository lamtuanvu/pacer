import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { statSync } from "node:fs";
import { join } from "node:path";
import { promisify } from "node:util";
import { readJson, writeJsonAtomic } from "../fsutil";
import { onPath } from "./login-env";
import type { Ctx } from "../types";

const versionCommand = promisify(execFile);
const cursorVersion = /^\d{4}\.\d{2}\.\d{2}-[0-9a-f]{7,40}$/i;
const grokVersion = /^grok (\d{1,5}\.\d{1,5}\.\d{1,5})(?:\s|$)/i;
const prefix = "cursor-agent is not the Cursor CLI (found: ";
type Cache = { at: number; identity: string; label: string };
const unverified = "Could not verify the Cursor CLI with cursor-agent --version.";
const missing = "cursor-agent was not found. Install the Cursor CLI.";
export const isCursorCliRefusal = (reason: string) => reason.startsWith(prefix) || reason === unverified || reason === missing;

/** The executable available to routing and the bundled provider, independent of repository PATH overrides. */
export function routedCursorCli(ctx: Ctx, loginPath: string | undefined): string | null {
  return loginPath === undefined ? ctx.which("cursor-agent") : onPath({ PATH: loginPath }, "cursor-agent");
}

/** Only validated build IDs, a known vendor/version, or a fixed fallback may reach disk or a task report. */
export async function cursorCliReason(ctx: Ctx, path: string | null, pathEnv: string | undefined,
  cacheOnly = false): Promise<string | undefined> {
  if (!path) return missing;
  let identity: string;
  try {
    const s = statSync(path, { bigint: true });
    identity = [s.dev, s.ino, s.size, s.ctimeNs, s.mtimeNs].join(":");
  } catch { return missing; }
  const key = createHash("sha256").update(JSON.stringify([path, pathEnv])).digest("hex");
  const file = join(ctx.pacerHome, "cache", `cursor-identity-${key}.json`);
  const cached = readJson<Cache>(file);
  let label: string;
  if (cached?.identity === identity && cached.at <= ctx.now && ctx.now - cached.at < 60) {
    label = cached.label;
  } else {
    if (cacheOnly) return "Cursor CLI identity has not been verified.";
    label = "unknown";
    try {
      const { stdout, stderr } = await versionCommand(path, ["--version"], {
        cwd: ctx.home, env: { HOME: ctx.home, PATH: pathEnv ?? "" }, timeout: 3000,
        killSignal: "SIGKILL", maxBuffer: 4096, encoding: "utf8",
      });
      const banner = (stdout + "\n" + stderr).trim();
      if (cursorVersion.test(banner)) label = banner;
      else {
        const grok = grokVersion.exec(banner);
        if (grok) label = `grok ${grok[1]}`;
      }
    } catch { label = "unverified"; }
    if (!ctx.readOnly) writeJsonAtomic(file, { at: ctx.now, identity, label });
  }
  if (label === "unverified") return unverified;
  if (cursorVersion.test(label)) return undefined;
  return prefix + (/^grok \d{1,5}\.\d{1,5}\.\d{1,5}$/.test(label) ? label : "unknown") + "). Repoint it to Cursor.";
}
