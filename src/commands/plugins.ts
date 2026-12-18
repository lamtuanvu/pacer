import { createInterface } from "node:readline";
import { assertCallerCanInvoke } from "../api/caller-policy";
import { callOp as rawCallOp } from "../api/ops";
import { CoreError } from "../core/errors";
import { plannerTools } from "../core/plugins";
import { localHuman } from "../messaging/participants";
import { pluginCli } from "../plugin/cli";
import { shutdownPlugins } from "../plugins";
import { runBundledPlugin } from "../plugins/run";
import type { Ctx } from "../types";
import { agentCallableConsent } from "../view-model/plugin-consent";
import { commandArgs } from "./accounts";
import { terminalLine } from "./terminal-text";
import type { Command, Result } from "./types";

const USAGE = "usage: pacer plugin list [--json] | enable <id> [--yes] | disable <id> | remove <id> | doctor [<id>] [--json]\n       pacer plugin settings get <id> | set <id> --values <json> [--rev <n>]   |   pacer plugin ui list [--json]\n       pacer plugin tools [--json] | tools <id> on|off   (let planner sessions use a plugin's tools)\n       pacer plugin install [--approve <fingerprint>] | update [--approve <fingerprint>] | status | uninstall   (pacer's own Orca panel plugin)";
/** `install`/`update`/`status`/`uninstall` manage pacer's own Orca panel plugin via the `orca` CLI; plugin settings are edited in Orca's own Settings UI, so `set` is no longer bridged. */
const ORCA_VERBS = ["uninstall", "install", "update", "status"];
/** Plugin commands share the service's executor-session policy. */
const callOp = (ctx: Ctx, name: string, params: Record<string, unknown>) => { assertCallerCanInvoke(ctx, name, params); return rawCallOp(ctx, name, params); };
/** The refusal, and the hint that says what to do instead, as `pacer api call` prints them. */
const fail = (code: number, e: unknown): Result => {
  const said = (e as { hint?: unknown } | null)?.hint, hint = typeof said === "string" ? said : "";
  return { code, out: "", err: `pacer: ${e instanceof Error ? e.message : String(e)}${hint ? `\n${terminalLine(hint)}` : ""}` };
};

async function confirm(question: string): Promise<boolean> {
  if (!process.stdin.isTTY) return false;
  const rl = createInterface({ input: process.stdin, output: process.stdout });
  try { return /^y(es)?$/i.test((await new Promise<string>(r => rl.question(`${question} [y/N] `, r))).trim()); } finally { rl.close(); }
}

interface Info { id: string; version: string; state: string; tier: string; bundled: boolean; contributes: string[]; error: string | null }
interface Report { id: string; ok: boolean; state: string; served: string[]; protocol: { host: string; plugin: string | null }; restarts: number; error: string | null; needs: string | null }

/** What happened to the plugin's skills in the connected harnesses, one line each (a harness that failed, a file kept or left). */
export const skillLines = (notes: string[] | undefined): string => (notes ?? []).map(note => `\n  skills: ${terminalLine(note).replace(/[\u200e\u200f]/g, "")}`).join("");

export async function pluginsCmd(args: string[], ctx: Ctx): Promise<Result> {
  const [verb, ...rest] = args;
  if (verb !== undefined && ORCA_VERBS.includes(verb)) return pluginCli(args, ctx);
  try {
    if (verb === "run") {
      if (rest.length !== 1) return { code: 2, out: "", err: "usage: pacer plugin run <id>" };
      const code = await runBundledPlugin(rest[0]);
      return { code, out: "", err: code === 0 ? "" : `pacer: no bundled plugin ${rest[0]}`, keepAlive: code === 0 };
    }
    const { pos, flags } = commandArgs(rest, ["values", "rev"], ["json", "yes"]);
    switch (verb) {
      case "list": {
        const { plugins } = await callOp(ctx, "plugin.list", {}) as { plugins: Info[] };
        if (flags.json) return { code: 0, out: JSON.stringify({ plugins }, null, 2), err: "" };
        const lines = plugins.map(p => `${p.id.padEnd(24)} ${p.version.padEnd(10)} ${p.state.padEnd(12)} ${p.tier.padEnd(10)} ${p.bundled ? "bundled" : "installed"}${p.contributes.length ? `  ${p.contributes.join(", ")}` : ""}${p.error ? `\n  ${p.error}` : ""}`);
        return { code: 0, out: lines.join("\n") || "no plugins", err: "" };
      }
      case "enable": {
        if (pos.length !== 1) throw Error(USAGE);
        let r = await callOp(ctx, "plugin.enable", { id: pos[0] }) as { id: string; state: string; needs?: string[]; surfaces?: string[]; workflows?: string[]; mcpTools?: string[]; commands?: string[]; agentSkills?: string[]; canvasChecks?: string[]; skillNotes?: string[] };
        if (r.state === "needs_grant" && (r.needs || r.workflows || r.surfaces)) {
          const adds = r.surfaces?.length ? ` and adds UI: ${r.surfaces.join(", ")}` : "";
          const flows = r.workflows?.length
            ? ` It contributes workflows (${r.workflows.join(", ")}): they can start agents in your repositories, ask you questions, and publish only through the publishing gate.`
            : "";
          const agents = agentCallableConsent(r);
          const ask = `${pos[0]} asks for: ${r.needs?.join(", ") || "no capabilities"}${adds}.${flows}${agents ? ` It also asks to: ${agents}` : ""} It runs as you, with your access, until plugin sandboxing lands. Grant and enable?`;
          if (!flags.yes && !(await confirm(ask))) return { code: 1, out: "", err: `pacer: ${pos[0]} not enabled. ${ask} Re-run with --yes to grant.` };
          r = await callOp(ctx, "plugin.enable", { id: pos[0], grant: true }) as typeof r;
        }
        return { code: 0, out: `${r.id}: ${r.state}${skillLines(r.skillNotes)}`, err: "" };
      }
      case "disable": {
        if (pos.length !== 1) throw Error(USAGE);
        const r = await callOp(ctx, "plugin.disable", { id: pos[0] }) as { id: string; state: string; skillNotes?: string[] };
        return { code: 0, out: `${r.id}: ${r.state}${skillLines(r.skillNotes)}`, err: "" };
      }
      case "remove": {
        if (pos.length !== 1) throw Error(USAGE);
        const r = await callOp(ctx, "plugin.remove", { id: pos[0] }) as { skillNotes?: string[] };
        return { code: 0, out: `removed ${pos[0]}${skillLines(r?.skillNotes)}`, err: "" };
      }
      case "doctor": {
        const { reports } = await callOp(ctx, "plugin.doctor", pos[0] ? { id: pos[0] } : {}) as { reports: Report[] };
        if (flags.json) return { code: 0, out: JSON.stringify({ reports }, null, 2), err: "" };
        const lines = reports.map(r => `${r.id.padEnd(24)} ${r.ok ? "ok" : "FAIL"}  ${r.state}  protocol ${r.protocol.plugin ?? "?"} (host ${r.protocol.host})  serves ${r.served.join(", ") || "-"}  restarts ${r.restarts}${r.error ? `\n  ${r.error}${r.needs && r.state === "refused" && !r.error.includes("needs host") ? ` (needs host ${r.needs})` : ""}` : ""}`);
        return { code: reports.every(r => r.ok) ? 0 : 1, out: lines.join("\n") || "no plugins", err: "" };
      }
      case "ui": {
        if (pos[0] !== "list") return { code: 2, out: "", err: USAGE };
        const { surfaces } = await callOp(ctx, "plugin.ui.list", {}) as { surfaces: { plugin: string; surface: string; id: string; title: string; visible: boolean }[] };
        if (flags.json) return { code: 0, out: JSON.stringify({ surfaces }, null, 2), err: "" };
        return { code: 0, out: surfaces.map(s => `${s.plugin.padEnd(24)} ${s.surface.padEnd(10)} ${s.id.padEnd(20)} ${s.title}${s.visible ? "" : "  (hidden)"}`).join("\n") || "no plugin surfaces", err: "" };
      }
      case "tools": {
        const [id, action] = pos;
        if (id === undefined) {
          const plugins = plannerTools(ctx);
          if (flags.json) return { code: 0, out: JSON.stringify({ plugins }, null, 2), err: "" };
          return { code: 0, out: plugins.map(p => `${p.id.padEnd(24)} ${p.allowed ? "on" : "off"}`).join("\n") || "no plugin has tools or commands", err: "" };
        }
        if (pos.length === 1) return { code: 2, out: "", err: `pacer plugin tools ${terminalLine(id)}: say on or off (pacer plugin tools ${terminalLine(id)} on|off)` };
        if (pos.length > 2) return { code: 2, out: "", err: "pacer plugin tools: too many arguments (pacer plugin tools <id> on|off)" };
        if (action !== "on" && action !== "off") return { code: 2, out: "", err: `pacer plugin tools: ${terminalLine(String(action))} is not on or off` };
        const params = { plugin: id, allow: action === "on" };
        assertCallerCanInvoke(ctx, "plugin.tool.allow", params);
        await rawCallOp(ctx, "plugin.tool.allow", params, { participant: localHuman(ctx) });
        return { code: 0, out: `planner sessions ${params.allow ? "may" : "may not"} use the tools and commands of ${id}`, err: "" };
      }
      case "settings": {
        const [action, id] = pos;
        if (!id || (action !== "get" && action !== "set")) return { code: 2, out: "", err: USAGE };
        const current = await callOp(ctx, "plugin.settings.get", { plugin: id }) as { values: Record<string, unknown>; rev: number };
        if (action === "get") return { code: 0, out: JSON.stringify(current, null, 2), err: "" };
        if (typeof flags.values !== "string") return { code: 2, out: "", err: "usage: pacer plugin settings set <id> --values '<json object>' [--rev <n>]" };
        let values: unknown;
        try { values = JSON.parse(flags.values); } catch { return { code: 2, out: "", err: "pacer: --values is not valid JSON" }; }
        if (!values || typeof values !== "object" || Array.isArray(values)) return { code: 2, out: "", err: "pacer: --values must be a JSON object" };
        const expect_rev = typeof flags.rev === "string" ? Number(flags.rev) : current.rev;
        const saved = await callOp(ctx, "plugin.settings.set", { plugin: id, values, expect_rev }) as { rev: number };
        return { code: 0, out: `saved ${id} settings (revision ${saved.rev})`, err: "" };
      }
      default: return { code: 2, out: "", err: USAGE };
    }
  } catch (e) {
    return fail(e instanceof CoreError ? 1 : 2, e);
  } finally {
    await shutdownPlugins(ctx);
  }
}

const usage = (cmd: string, desc: string): string => `${cmd.padEnd(47)}${desc}`;
export const COMMANDS: Command[] = [
  { name: "plugin", usage: usage("plugin list|enable|disable|remove|doctor", "manage plugins (install/update/status/uninstall: the Orca panel plugin)"), run: pluginsCmd },
];
