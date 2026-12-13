import { beforeEach, expect, test } from "bun:test";
import { fakeCtx } from "./helpers";
import { discoveryCmd, discoveryCommand } from "../src/commands/discovery";
import { findCommand } from "../src/commands";
import { clearIdentityCache, setIdentityPlatformForTests } from "../src/identity/store";

beforeEach(() => { clearIdentityCache(); setIdentityPlatformForTests("linux"); });
function setup() { const ctx = fakeCtx(); ctx.env.PACER_API = "inprocess"; return ctx; }
const home = { key: "0123456789abcdef0123456789abcdef", label: "home", iface: "en0" };
// The ops are served by the Rust service; the CLI is tested against a recording client.
const found = (id: string, name: string) => ({ discoveryId: id, name, version: "1", lastSeen: 1, silenced: false });
const fake = (answers: Record<string, unknown>) => {
  const calls: [string, any][] = [];
  const client = { call: async (op: string, params: any) => { calls.push([op, params]); return answers[op]; }, close() {} } as any;
  return { calls, connect: async () => client };
};
const listing = (...machines: ReturnType<typeof found>[]) => ({ available: true, enabled: true, rev: 1, networksRev: 1, network: null, found: machines });

test("ls lists found machines; ignore accepts an unambiguous id prefix", async () => {
  const id = "abcd" + "a".repeat(22);
  const { calls, connect } = fake({ "discovery.list": listing(found(id, "studio")), "discovery.respond": { ok: true } });
  const ls = await discoveryCmd(["ls", "--json"], setup(), connect);
  expect(JSON.parse(ls.out).found[0].name).toBe("studio");
  const text = await discoveryCmd(["ls"], setup(), connect);
  expect(text.out).toContain("abcdaaaa  studio");
  expect(text.out).toContain("unverified");
  const r = await discoveryCmd(["ignore", "abcd"], setup(), connect);
  expect(r.code).toBe(0);
  expect(calls.at(-1)).toEqual(["discovery.respond", { discoveryId: id, action: "ignore" }]);
});

test("an ambiguous or unknown prefix exits 2", async () => {
  const { connect } = fake({ "discovery.list": listing(found("abcd" + "a".repeat(22), "one"), found("abce" + "a".repeat(22), "two")) });
  const amb = await discoveryCmd(["later", "abc"], setup(), connect);
  expect(amb.code).toBe(2);
  expect(amb.err).toContain("ambiguous");
  const none = await discoveryCmd(["pair", "zzz"], setup(), connect);
  expect(none.code).toBe(2);
  expect(none.err).toContain("not found");
});

test("pair without a pairing plugin says so", async () => {
  const { connect } = fake({ "discovery.list": listing(found("abcd" + "a".repeat(22), "one")), "discovery.respond": { ok: true, pairing: { handedOver: false } } });
  const r = await discoveryCmd(["pair", "abcd"], setup(), connect);
  expect(r.code).toBe(0);
  expect(r.out).toContain("No plugin");
});

test("network and mute-network need a current network; bad usage exits 2; the command is registered", async () => {
  const { connect } = fake({ "discovery.network.get": { rev: 1, networksRev: 1, current: null, networks: [] } });
  const net = await discoveryCmd(["network", "--json"], setup(), connect);
  expect(net.code).toBe(0);
  expect(JSON.parse(net.out)).toMatchObject({ current: null, networks: [] });
  const set = await discoveryCmd(["network", "--advertise", "on"], setup(), connect);
  expect(set.code).toBe(2);
  expect(set.err).toContain("network");
  expect((await discoveryCmd(["mute-network"], setup(), connect)).code).toBe(2);
  expect((await discoveryCmd(["bogus"], setup(), connect)).code).toBe(2);
  expect((await discoveryCmd(["network", "--advertise", "maybe"], setup(), connect)).code).toBe(2);
  expect(findCommand("discovery")).toBe(discoveryCommand);
});

test("network --advertise sends networksRev as expect_rev", async () => {
  const calls: [string, any][] = [];
  const view = { rev: 40, networksRev: 3, current: home.key, networks: [{ key: home.key, label: "home", advertise: null, muted: false }] };
  const client = { call: async (op: string, params: any) => { calls.push([op, params]); return view; }, close() {} } as any;
  const r = await discoveryCmd(["network", "--advertise", "on"], setup(), async () => client);
  expect(r.code).toBe(0);
  expect(calls[1]).toEqual(["discovery.network.set", { network: home.key, advertise: true, expect_rev: 3 }]);
});

test("ls names the network once, whether it has an SSID or only the neutral label", async () => {
  const listing = (label: string) => ({ available: true, enabled: true, rev: 1, networksRev: 1, found: [], network: { key: home.key, label, advertise: null, muted: false, name: "pacer-k3x9" } });
  const client = (label: string) => async () => ({ call: async () => listing(label), close() {} }) as never;
  const neutral = await discoveryCmd(["ls"], fakeCtx(), client("Network 1dab25"));
  expect(neutral.out.split("\n")[0]).toBe("Network 1dab25: not answered as pacer-k3x9.");
  const ssid = await discoveryCmd(["ls"], fakeCtx(), client("home-wifi"));
  expect(ssid.out.split("\n")[0]).toBe("Network home-wifi: not answered as pacer-k3x9.");
});

test("on and off send only enabled", async () => {
  const calls: [string, any][] = [];
  const client = { call: async (op: string, params: any) => { calls.push([op, params]); return { enabled: params.enabled, rev: 1, networksRev: 1 }; }, close() {} } as any;
  expect((await discoveryCmd(["off"], setup(), async () => client)).code).toBe(0);
  expect(calls).toEqual([["discovery.set", { enabled: false }]]);
});

test("an executor session may list but not change discovery (S1)", async () => {
  // With a work grant, dashboardClient still talks to the service with the owner bearer, so the CLI applies the caller policy.
  const calls: string[] = [];
  const listing = { available: true, enabled: true, rev: 1, networksRev: 1, network: null, found: [{ discoveryId: "abcd" + "a".repeat(22), name: "studio", version: "1", lastSeen: 1, silenced: false }] };
  const client = { call: async (op: string) => { calls.push(op); return listing; }, close() {} } as any;
  const ctx = fakeCtx({ env: { PACER_ROLE: "executor" } });
  expect((await discoveryCmd(["ls", "--json"], ctx, async () => client)).code).toBe(0);
  for (const args of [["off"], ["on"], ["pair", "abcd"], ["later", "abcd"], ["ignore", "abcd"]]) {
    const r = await discoveryCmd(args, ctx, async () => client);
    expect(r.code).toBe(2);
    expect(r.err).toContain("PACER_ROLE=executor");
  }
  expect(calls.every(op => op === "discovery.list")).toBe(true);
});

test("an executor session cannot change the advertise answer or mute the network (S1)", async () => {
  const calls: string[] = [];
  const view = { rev: 40, networksRev: 3, current: home.key, networks: [{ key: home.key, label: "home", advertise: null, muted: false }] };
  const client = { call: async (op: string) => { calls.push(op); return view; }, close() {} } as any;
  const ctx = setup();
  ctx.env.PACER_ROLE = "executor";
  for (const args of [["network", "--advertise", "on"], ["mute-network"]]) {
    const r = await discoveryCmd(args, ctx, async () => client);
    expect(r.code).toBe(2);
    expect(r.err).toContain("PACER_ROLE=executor");
  }
  expect(calls).not.toContain("discovery.network.set");
});

test("ls prints the warning when the state file could not be read (N7)", async () => {
  const listing = { available: true, enabled: false, warning: "The discovery state file could not be read, so discovery is off.", rev: 1, networksRev: 1, found: [], network: null };
  const r = await discoveryCmd(["ls"], fakeCtx(), async () => ({ call: async () => listing, close() {} }) as never);
  expect(r.out.split("\n").slice(0, 2)).toEqual(["Discovery is off.", listing.warning]);
});
