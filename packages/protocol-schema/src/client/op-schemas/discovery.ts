// Operation schemas for src/api/ops-discovery (A1b). Verbatim from the registry; handlers stay in src.
import { schema, type OpSchema } from "./types";
import { z } from "zod";

export const discoveryOps = {
  "discovery.list": schema({ description: "LAN discovery status on the current network and up to 100 pacer machines seen there, most recent first. Names and versions are unverified. warning is set when the state file could not be read and discovery failed closed. network.name is the machine name this machine advertises.", params: z.object({}) }),
  "discovery.set": schema({ description: "Turn LAN discovery (listening and advertising) on or off on this machine. Off closes the open prompts. It is machine-local state, not strategy, so it works before setup. expect_rev is networksRev from discovery.list or discovery.network.get.", params: z.object({ enabled: z.boolean(), expect_rev: z.number().int().nonnegative().safe().optional() }) }),
  "discovery.respond": schema({ description: "Answer a found-machine prompt: pair (hands over to a pairing plugin if one is installed; a hand-over closes the prompt), later (silence for 7 days), ignore (permanently) or mute-network (no more prompts on that machine's network).", params: z.object({ discoveryId: z.string().regex(/^[a-z2-7]{26}$/), action: z.enum(["pair", "later", "ignore", "mute-network"]) }) }),
  "discovery.network.get": schema({ description: "Per-network advertising answers, with networksRev (the revision discovery.network.set expects) and the current network's key.", params: z.object({}) }),
  "discovery.network.set": schema({ description: "Allow or stop advertising this machine on a network, mute its prompts, or reset its discovery id. expect_rev is networksRev from discovery.list or discovery.network.get; LAN traffic does not change it.", params: z.object({ network: z.string().regex(/^[0-9a-f]{32}$/), advertise: z.boolean().optional(), muted: z.boolean().optional(), resetId: z.boolean().optional(), expect_rev: z.number().int().nonnegative().safe() }) }),
} as const satisfies Record<string, OpSchema>;
