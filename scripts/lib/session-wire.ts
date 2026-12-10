import { readFileSync } from "node:fs";
import { join } from "node:path";
import { isVersion } from "./release-manifest";

/** Session socket framing used by live scripts (trimmed copy of the service's session framing and hello; no src/ import). */
export const FrameType = { hello: 1, snapshot: 2, output: 3, resize: 4, control: 5, resync: 6, exit: 7, take: 8, release: 9, input: 10, size: 11, focus: 12, deliver: 13, granted: 14, delivered: 15 } as const;
export const MAX_FRAME = 16 * 1024 * 1024;
export function wire(type: number, body: unknown): Buffer {
  const data = body instanceof Uint8Array ? Buffer.from(body) : Buffer.from(JSON.stringify(body));
  if (data.length > MAX_FRAME) throw Error("session frame too large");
  const h = Buffer.alloc(5); h[0] = type; h.writeUInt32BE(data.length, 1); return Buffer.concat([h, data]);
}
/** Session protocol range this client speaks. */
export const SESSION_PROTOCOL: readonly [number, number] = [1, 2];

/** The checkout's own version (the `pacer` field of a session hello), read from the repository package.json. */
function checkoutVersion(): string {
  try {
    const pkg = JSON.parse(readFileSync(join(import.meta.dir, "..", "..", "package.json"), "utf8")) as { version?: unknown };
    return typeof pkg.version === "string" && isVersion(pkg.version) ? pkg.version : "0.0.0-dev";
  } catch { return "0.0.0-dev"; }
}
export function clientHello(): { versions: [number, number]; pacer: string } {
  return { versions: [SESSION_PROTOCOL[0], SESSION_PROTOCOL[1]], pacer: checkoutVersion() };
}

export interface Frame { type: number; data: Buffer; ms?: number }
export class WireDecoder {
  private pending = Buffer.alloc(0);
  push(data: Uint8Array): Frame[] {
    this.pending = Buffer.concat([this.pending, data]); const frames: Frame[] = [];
    while (this.pending.length >= 5) {
      const n = this.pending.readUInt32BE(1);
      if (n > MAX_FRAME) throw Error("session frame too large");
      if (this.pending.length < 5 + n) break;
      frames.push({ type: this.pending[0]!, data: this.pending.subarray(5, 5 + n) }); this.pending = this.pending.subarray(5 + n);
    }
    return frames;
  }
}
export function parseVersions(value: unknown): [number, number] | null {
  if (!Array.isArray(value) || value.length !== 2) return null;
  const [min, max] = value;
  return Number.isInteger(min) && Number.isInteger(max) && min > 0 && max > 0 && min <= max ? [min, max] : null;
}
/** Highest shared version. A client without a range speaks v1. */
export function negotiate(client: readonly [number, number] | null, host: readonly [number, number] = SESSION_PROTOCOL): number | null {
  const [min, max] = client ?? [1, 1];
  const top = Math.min(max, host[1]);
  return top >= Math.max(min, host[0]) ? top : null;
}
export const DELIVERY_TIMING = { quietMs: 1500, windowMs: 2000, timeoutMs: 10000, maxWindowMs: 10000 };
export type DeliveryTiming = typeof DELIVERY_TIMING;
export const viewerLabel = (h: { client?: unknown; label?: unknown }) =>
  `${h.client === "app" ? "app" : "cli"}:${String(h.label ?? "viewer").replace(/[\x00-\x1f\x7f]/g, "").slice(0, 64)}`;
export const viewerName = (label: string) => label.replace(/^(?:app|cli):/, "") || "another viewer";
