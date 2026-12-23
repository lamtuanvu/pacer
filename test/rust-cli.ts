// The Rust `pacer` front door as a test subject: runs `pacer <args>` in a child with a caller's Ctx environment, a temporary HOME and
// PACER_HOME, and no real service. `PACER_RUST_BIN` names the binary; the default is this checkout's `$CARGO_TARGET_DIR/debug/pacer`.
import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { join } from "node:path";
import { frontDoorBinary } from "../scripts/lib/rust-ops";
import type { Ctx } from "../src/types";
import { tmpDir } from "./helpers";
import { closedPort } from "./child-env";

export interface CliResult { code: number; out: string; err: string }

export function rustPacerBinary(): string {
  return process.env.PACER_RUST_BIN ?? frontDoorBinary(join(import.meta.dir, ".."));
}

/** The environment a Rust child gets for `ctx`: a temporary home, no login shell, no real service, no self repair. */
function childEnv(ctx: Ctx, port?: number): Record<string, string> {
  const env: Record<string, string> = {
    PATH: process.env.PATH ?? "",
    HOME: ctx.home, PACER_HOME: ctx.pacerHome,
    PACER_LOGIN_ENV: "off", PACER_NO_SELF_REPAIR: "1", PACER_NO_UPDATE_CHECK: "1", PACER_CORE: "off", PACER_BACKEND: "direct",
  };
  for (const [key, value] of Object.entries(ctx.env)) if (value !== undefined) env[key] = value;
  if (port !== undefined) env.PACER_PORT = String(port);
  return env;
}

export interface RustService { port: number; stop(): Promise<void> }

/** `pacer serve` on a free port over `ctx`'s state. Stopped by its pid when `stop` runs; never the real service or port. */
export async function startRustService(ctx: Ctx): Promise<RustService> {
  const port = closedPort();
  const child = spawn(rustPacerBinary(), ["serve", "--port", String(port)], { cwd: ctx.home, env: childEnv(ctx, port), stdio: "ignore" });
  const stop = async () => {
    if (child.exitCode !== null || child.signalCode !== null) return;
    const exited = new Promise<void>(resolve => child.once("exit", () => resolve()));
    child.kill("SIGTERM");
    await Promise.race([exited, new Promise<void>(resolve => setTimeout(() => { child.kill("SIGKILL"); resolve(); }, 5_000))]);
  };
  for (let i = 0; i < 100; i++) {
    if (child.exitCode !== null) throw new Error(`pacer serve exited with ${child.exitCode}`);
    try { if ((await fetch(`http://127.0.0.1:${port}/health`)).ok) return { port, stop }; } catch { /* not listening yet */ }
    await new Promise(resolve => setTimeout(resolve, 100));
  }
  await stop();
  throw new Error("pacer serve did not answer /health");
}

export const rustPacerAvailable = (): boolean => existsSync(rustPacerBinary());

const shellQuote = (word: string) => `'${word.replaceAll("'", `'\\''`)}'`;

/**
 * Runs the Rust CLI as `ctx`'s caller. `tty` runs it on a pseudo-terminal (through `script`), as a person at their own terminal;
 * otherwise stdin is a closed pipe. Bun's stdin pipe is a socket, which macOS `script` refuses, so it gets no input there.
 */
export async function rustMain(args: string[], ctx: Ctx, o: { tty?: boolean; cwd?: string; service?: RustService } = {}): Promise<CliResult> {
  const env = childEnv(ctx, o.service?.port);
  const cwd = o.cwd ?? tmpDir();
  const binary = rustPacerBinary();
  const [file, argv] = !o.tty ? [binary, args]
    : process.platform === "darwin" ? ["script", ["-q", "/dev/null", binary, ...args]]
    : ["script", ["-qec", [binary, ...args].map(shellQuote).join(" "), "/dev/null"]];
  return new Promise((resolve, reject) => {
    const child = spawn(file, argv, { cwd, env, stdio: [o.tty && process.platform === "darwin" ? "ignore" : "pipe", "pipe", "pipe"] });
    let out = "", err = "";
    child.stdout!.on("data", chunk => { out += chunk; });
    child.stderr!.on("data", chunk => { err += chunk; });
    child.on("error", reject);
    if (!o.tty) child.stdin!.end();
    child.on("close", code => resolve({ code: code ?? 1, out: out.replaceAll("\r\n", "\n").trim(), err: err.replaceAll("\r\n", "\n").trim() }));
  });
}
