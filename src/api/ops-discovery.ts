import { OP_SCHEMAS } from "@pacer/protocol-schema/client/ops";
import { z } from "zod";
import { CoreError } from "../core/errors";
import { publishConfigChange } from "../core/events";
import type { Ctx } from "../types";
import type { OpDef } from "./ops";

const op = <P extends z.ZodTypeAny>(definition: OpDef<P>) => definition as unknown as OpDef;
const discovery = () => import("../discovery");
const nowS = () => Math.floor(Date.now() / 1000);
/** discovery.list returns at most this many found machines, most recently seen first. */
export const FOUND_MAX = 100;

async function list(ctx: Ctx) {
  const d = await discovery();
  const s = d.readState(ctx), now = nowS();
  const found = await d.currentNetwork(ctx), net = found ? { ...found, key: d.networkKey(s, found) } : null;
  const entry = net ? s.networks[net.key] : undefined;
  const { ensureIdentity } = await import("../identity/store");
  return {
    available: d.radioStatus().available,
    enabled: s.enabled,
    network: net ? { key: net.key, label: net.label, advertise: entry?.advertise ?? null, muted: entry?.muted ?? false, name: (await ensureIdentity(ctx)).name } : null,
    ...(s.corrupt ? { warning: "The discovery state file could not be read, so discovery is off. Turn it on again to start over." } : {}),
    found: Object.values(s.seen).sort((a, b) => b.lastSeen - a.lastSeen).slice(0, FOUND_MAX).map(x => ({
      discoveryId: x.discoveryId, name: x.name, version: x.version, lastSeen: x.lastSeen, silenced: d.isSilenced(s, x.discoveryId, now),
    })),
    rev: s.rev,
    networksRev: s.networksRev,
  };
}

async function networks(ctx: Ctx) {
  const d = await discovery();
  const s = d.readState(ctx), net = await d.currentNetwork(ctx);
  return { rev: s.rev, networksRev: s.networksRev, current: net ? d.networkKey(s, net) : null, networks: Object.entries(s.networks).map(([key, n]) => ({ key, label: n.label, advertise: n.advertise, muted: n.muted })) };
}

/** Writes publish a `discovery` config change, so clients refetch and attention is re-derived. */
async function mutation<T>(ctx: Ctx, action: () => Promise<T>): Promise<T> {
  const result = await action();
  await publishConfigChange(ctx, "discovery");
  return result;
}

/** Client protocol v3 LAN discovery ops. Executor sessions get not_allowed for set, respond and network.set (caller policy). */
export const discoveryOps: Record<string, OpDef> = {
  "discovery.list": op({ ...OP_SCHEMAS["discovery.list"], handler: ctx => list(ctx) }),
  "discovery.set": op({ ...OP_SCHEMAS["discovery.set"], handler: (ctx, p) => mutation(ctx, async () => {
      const s = await (await discovery()).updateState(ctx, st => { st.enabled = p.enabled; }, p.expect_rev, { recover: true });
      return { enabled: s.enabled, rev: s.rev, networksRev: s.networksRev };
    }) }),
  "discovery.respond": op({ ...OP_SCHEMAS["discovery.respond"], handler: async (ctx, p) => {
      const d = await discovery();
      const seen = d.readState(ctx).seen[p.discoveryId];
      if (!seen) throw new CoreError("not_found", "That machine is no longer in the list.");
      if (p.action === "pair") {
        const pairing = await (await import("../discovery/handover")).pair(ctx, seen);
        // A hand-over closes the prompt, so clients refetch and attention is re-derived.
        if (pairing.handedOver) await publishConfigChange(ctx, "discovery");
        return { ok: true as const, pairing };
      }
      return mutation(ctx, async () => {
        const now = nowS();
        await d.updateState(ctx, s => {
          if (p.action === "later") s.silenced[p.discoveryId] = now + d.SILENCE_LATER_S;
          if (p.action === "ignore") s.silenced[p.discoveryId] = "forever";
          if (p.action === "mute-network" && s.networks[seen.network]) s.networks[seen.network].muted = true;
        });
        return { ok: true as const };
      });
    } }),
  "discovery.network.get": op({ ...OP_SCHEMAS["discovery.network.get"], handler: ctx => networks(ctx) }),
  "discovery.network.set": op({ ...OP_SCHEMAS["discovery.network.set"], handler: (ctx, p) => mutation(ctx, async () => {
      const d = await discovery();
      await d.updateState(ctx, s => {
        const n = s.networks[p.network];
        if (!n) throw new CoreError("not_found", "Unknown network.");
        if (p.advertise !== undefined) { n.advertise = p.advertise; n.askedAt = nowS(); }
        if (p.muted !== undefined) n.muted = p.muted;
        if (p.resetId) d.resetNetworkId(n);
      }, p.expect_rev);
      return networks(ctx);
    }) }),
};
