// The loopback ports pacer itself listens on, as this process knows them while it runs: the service's public and backend ports.
// A built screen may not be loaded from them, and a page may not reach them (url-report.ts). Read at the time of use, never listed.
import type { Ctx } from "../types";
import { DEFAULT_PORT } from "./constants";

const registered = new Map<number, number>();

/** Notes a port pacer listens on; returns what undoes it (once). */
export function registerOwnPort(port: number): () => void {
  if (!Number.isInteger(port) || port <= 0) return () => {};
  registered.set(port, (registered.get(port) ?? 0) + 1);
  let done = false;
  return () => {
    if (done) return;
    done = true;
    const left = (registered.get(port) ?? 1) - 1;
    if (left > 0) registered.set(port, left); else registered.delete(port);
  };
}

/** Every port pacer listens on: those registered by the running service, and the one its configuration names (PACER_PORT, else the default). */
export function ownPorts(ctx: Pick<Ctx, "env">): Set<number> {
  const configured = Number(ctx.env.PACER_PORT ?? DEFAULT_PORT);
  return new Set([...registered.keys(), ...(Number.isInteger(configured) && configured > 0 ? [configured] : [])]);
}
