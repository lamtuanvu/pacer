// The loopback ports pacer itself listens on: the service's public and backend ports. A built screen may not be loaded from them,
// and a page may not reach them (url-report.ts). This module owns the list. The running service registers its ports here and
// publishes them in a file under its PACER_HOME, so a process that is not the service (a CLI-local plugin call) knows them too,
// whatever --port the service was started with. Read at the time of use.
import { mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { randomBytes } from "node:crypto";
import type { Ctx } from "../types";
import { DEFAULT_PORT } from "./constants";

const registered = new Map<number, number>();
const PORTS_FILE = "own-ports.json";
const portsFile = (pacerHome: string) => join(pacerHome, "state", PORTS_FILE);
const isPort = (port: unknown): port is number => Number.isInteger(port) && (port as number) > 0 && (port as number) < 65536;

/** Notes a port pacer listens on; returns what undoes it (once). */
export function registerOwnPort(port: number): () => void {
  if (!isPort(port)) return () => {};
  registered.set(port, (registered.get(port) ?? 0) + 1);
  let done = false;
  return () => {
    if (done) return;
    done = true;
    const left = (registered.get(port) ?? 1) - 1;
    if (left > 0) registered.set(port, left); else registered.delete(port);
  };
}

/** The running service's ports, written for other processes of the same home; returns what removes them (once, and only its own file). */
export function publishOwnPorts(pacerHome: string, ports: readonly number[]): () => void {
  const path = portsFile(pacerHome), text = JSON.stringify({ pid: process.pid, ports: [...new Set(ports.filter(isPort))] });
  try {
    mkdirSync(join(pacerHome, "state"), { recursive: true, mode: 0o700 });
    const tmp = `${path}.${process.pid}.${randomBytes(6).toString("hex")}.tmp`;
    writeFileSync(tmp, text, { mode: 0o600 });
    renameSync(tmp, path);
  } catch { return () => {}; }
  let done = false;
  return () => {
    if (done) return;
    done = true;
    try { if (readFileSync(path, "utf8") === text) rmSync(path, { force: true }); } catch { /* already gone */ }
  };
}

const alive = (pid: number): boolean => { try { process.kill(pid, 0); return true; } catch (e) { return (e as { code?: string }).code === "EPERM"; } };

/** The ports a running service of this home published, or none when no service of this home is running. */
function publishedPorts(pacerHome: string): number[] {
  try {
    const raw = JSON.parse(readFileSync(portsFile(pacerHome), "utf8")) as { pid?: unknown; ports?: unknown };
    if (!Number.isInteger(raw.pid) || (raw.pid as number) <= 0 || !Array.isArray(raw.ports) || !alive(raw.pid as number)) return [];
    return raw.ports.filter(isPort);
  } catch { return []; }
}

/** Every port pacer listens on: those this process registered, those the home's running service published, and the one the configuration names (PACER_PORT, else the default). */
export function ownPorts(ctx: Pick<Ctx, "env" | "pacerHome">): Set<number> {
  const configured = Number(ctx.env.PACER_PORT ?? DEFAULT_PORT);
  return new Set([...registered.keys(), ...publishedPorts(ctx.pacerHome), ...(isPort(configured) ? [configured] : [])]);
}
