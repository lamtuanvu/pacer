/**
 * The macOS service registration text a live fixture writes (pure text generation, copied from the service's
 * plist writer; no src/ import and no launchctl). The caller supplies the fixture label.
 */
import { dirname, join } from "node:path";
import type { ScriptCtx } from "./script-ctx";

/** The real service's launchd label. Scripts use it only to refuse it. */
export const LABEL = "com.pacer.serve";
const MARKER = "Managed by pacer service";
const xml = (s: string) => s.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;").replaceAll('"', "&quot;").replaceAll("'", "&apos;");

function servicePATH(ctx: Pick<ScriptCtx, "env" | "which">): string {
  const dirs = (ctx.env.PATH ?? process.env.PATH ?? "").split(":");
  for (const tool of ["orca", "codex", "claude", "cursor-agent", "opencode", "arkcli", "bun"]) {
    const path = ctx.which(tool); if (path) dirs.push(dirname(path));
  }
  return [...new Set(dirs.filter(Boolean))].join(":");
}

export function plist(ctx: Pick<ScriptCtx, "home" | "pacerHome" | "env" | "which">, argv: string[], label: string): string {
  const str = (s: string) => `<string>${xml(s)}</string>`;
  const log = join(ctx.pacerHome, "logs/serve.log");
  return `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<!-- ${MARKER} -->
<plist version="1.0"><dict>
<key>Label</key>${str(label)}
<key>ProgramArguments</key><array>${[...argv, "serve"].map(str).join("")}</array>
<key>EnvironmentVariables</key><dict><key>HOME</key>${str(ctx.home)}<key>PATH</key>${str(servicePATH(ctx))}<key>PACER_HOME</key>${str(ctx.pacerHome)}${ctx.env.PACER_PORT ? `<key>PACER_PORT</key>${str(ctx.env.PACER_PORT)}` : ""}</dict>
<key>RunAtLoad</key><true/><key>KeepAlive</key><true/>
<key>ThrottleInterval</key><integer>10</integer><key>ProcessType</key>${str("Standard")}
<key>StandardOutPath</key>${str(log)}<key>StandardErrorPath</key>${str(log)}
</dict></plist>
`;
}
