import { fstatSync } from "node:fs";
import { assertCallerCanInvoke } from "../api/caller-policy";
import { ApiError } from "../api/client-types";
import { callPluginOp } from "../api/plugin-tools-client";
import type { CommandResult } from "../plugins/tool-call";
import { PLUGIN_ID, TOOL_INPUT_MAX_BYTES } from "../plugins/tools-protocol";
import type { Ctx } from "../types";
import { terminalText } from "./terminal-text";
import type { Command, Result } from "./types";

const USAGE = "usage: pacer x [--stdin] <plugin> <command> [args...]";

/**
 * One pass that removes every `strip(i)` match (the end index of the escape sequence starting at `i`, or -1).
 * A failed match tells how far it looked (`blocked`): a start before that point cannot match either, so the pass is
 * linear however many starts a hostile plugin writes (a regex retried each one over the rest of the text).
 */
function stripSequences(text: string, starts: (code: number) => boolean, match: (text: string, at: number) => { end: number; failedAt: number }): string {
  let out = "", last = 0, blocked = 0;
  for (let i = 0; i < text.length; i++) {
    if (i < blocked || !starts(text.charCodeAt(i))) continue;
    const found = match(text, i);
    if (found.end >= 0) { out += text.slice(last, i); last = found.end; i = found.end - 1; blocked = 0; }
    else blocked = Math.max(blocked, found.failedAt);
  }
  return out + text.slice(last);
}

const inRange = (code: number, from: number, to: number) => code >= from && code <= to;

/** `ESC [` or C1 CSI, parameters `0-?`, intermediates ` -/`, a final byte `@-~`. */
function csi(text: string, at: number): { end: number; failedAt: number } {
  let i = at + (text.charCodeAt(at) === 0x1b ? 2 : 1);
  if (text.charCodeAt(at) === 0x1b && text.charCodeAt(at + 1) !== 0x5b) return { end: -1, failedAt: 0 };
  while (i < text.length && inRange(text.charCodeAt(i), 0x30, 0x3f)) i++;
  while (i < text.length && inRange(text.charCodeAt(i), 0x20, 0x2f)) i++;
  return i < text.length && inRange(text.charCodeAt(i), 0x40, 0x7e) ? { end: i + 1, failedAt: 0 } : { end: -1, failedAt: 0 };
}

/** `ESC ] P X ^ _` or a C1 string introducer, then text up to BEL, `ESC \` or ST. */
function controlString(text: string, at: number): { end: number; failedAt: number } {
  const first = text.charCodeAt(at);
  let i = at + 1;
  if (first === 0x1b) {
    if (!"]PX^_".includes(text[i] ?? "\0") || i >= text.length) return { end: -1, failedAt: 0 };
    i++;
  }
  while (i < text.length) {
    const code = text.charCodeAt(i);
    if (code === 0x07 || code === 0x9c) return { end: i + 1, failedAt: 0 };
    if (code === 0x1b) {
      if (text.charCodeAt(i + 1) === 0x5c) return { end: i + 2, failedAt: 0 };
      return { end: -1, failedAt: i };
    }
    i++;
  }
  return { end: -1, failedAt: text.length };
}

/** A plugin's text for the person's terminal: whole escape sequences go first, so no `[31m` is left behind. Linear in the text. */
export const pluginText = (text: string): string => {
  const noCsi = stripSequences(text, code => code === 0x1b || code === 0x9b, csi);
  return terminalText(stripSequences(noCsi, code => code === 0x1b || code === 0x90 || code === 0x98 || code === 0x9d || code === 0x9e || code === 0x9f, controlString));
};

/** What is piped or redirected in, up to the protocol's limit. A terminal or /dev/null is no input. */
export async function readPiped(stream: ReadableStream<Uint8Array> = Bun.stdin.stream()): Promise<string | undefined> {
  const chunks: Uint8Array[] = [];
  let bytes = 0;
  for await (const chunk of stream as unknown as AsyncIterable<Uint8Array>) {
    bytes += chunk.byteLength;
    if (bytes > TOOL_INPUT_MAX_BYTES) throw new Error(`standard input is over ${TOOL_INPUT_MAX_BYTES / 1024} KiB`);
    chunks.push(chunk);
  }
  if (!bytes) return undefined;
  try { return new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(Buffer.concat(chunks)); }
  catch { throw new Error("standard input is not UTF-8 text"); }
}

/**
 * Asked for with --stdin: like any filter, waits for the input to end. A pipe nobody writes to or closes would wait in
 * silence, so it says so. Without --stdin pacer x never reads it: an agent's shell leaves standard input an open pipe.
 */
async function pipedInput(): Promise<string | undefined> {
  if (process.stdin.isTTY) return undefined;
  try {
    const stat = fstatSync(0);
    if (!stat.isFIFO() && !stat.isFile() && !stat.isSocket()) return undefined;
  } catch { return undefined; }
  const note = setTimeout(() => process.stderr.write("pacer: waiting for standard input to end; for none, add </dev/null\n"), 2000);
  try { return await readPiped(); } finally { clearTimeout(note); }
}

export interface XDeps { stdin?: () => Promise<string | undefined> }

export async function xCmd(args: string[], ctx: Ctx, deps: XDeps = {}): Promise<Result> {
  // Everything after the command is the plugin's, flags that pacer knows included.
  const asked = args[0] === "--stdin";
  const [plugin, command, ...argv] = asked ? args.slice(1) : args;
  if (!plugin) return { code: 2, out: "", err: USAGE };
  const shown = (text: string) => JSON.stringify(Array.from(pluginText(text)).slice(0, 40).join(""));
  if (!PLUGIN_ID.test(plugin)) return { code: 2, out: "", err: `pacer x: ${shown(plugin)} is not a plugin name (lowercase letters, digits and hyphens); see pacer plugin list` };
  if (!command) return { code: 2, out: "", err: `pacer x: name a command of ${plugin}: pacer x ${plugin} <command> [args...]` };
  if (!PLUGIN_ID.test(command)) return { code: 2, out: "", err: `pacer x: ${shown(command)} is not a command name (lowercase letters, digits and hyphens)` };
  try {
    // Before standard input is read, which may wait.
    assertCallerCanInvoke(ctx, "plugin.command.run", { plugin, command, argv });
    const stdin = asked ? await (deps.stdin ?? pipedInput)() : undefined;
    const result = await callPluginOp<CommandResult>(ctx, "plugin.command.run", { plugin, command, argv, ...(stdin === undefined ? {} : { stdin }) });
    return { code: result.exitCode, out: pluginText(result.stdout), err: pluginText(result.stderr) };
  } catch (error) {
    const hint = error instanceof ApiError && error.hint ? `\n${error.hint}` : "";
    return { code: 1, out: "", err: pluginText(`pacer: ${error instanceof Error ? error.message : String(error)}${hint}`) };
  }
}

export const COMMANDS: Command[] = [
  { name: "x", usage: `${"x [--stdin] <plugin> <command> [args...]".padEnd(47)}run a plugin's command; its arguments are passed as typed`, run: xCmd },
];
