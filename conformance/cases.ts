import { createPublicKey, verify } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { EXAMPLE_TOOLS, installExampleTools, installFixture, type FixtureName } from "./install";
import { HostError, type HostClient } from "./host";

export interface CaseContext {
  home: string; pluginsDir: string;
  install(name: FixtureName, overrides?: Parameters<typeof installFixture>[2]): string;
  host(options?:{subscribe?:boolean}): Promise<HostClient>;
  sleep(ms: number): Promise<void>;
  publishTaskEvent(id:string):Promise<void>;
}
export interface ConformanceCase { name: string; run(t: CaseContext): Promise<void> }

/** Verify an ed25519 signature against a machine id: the RFC 4648 base32 (lowercase, unpadded) raw public key. */
function machineVerifies(machineId: string, message: Buffer, signature: Buffer): boolean {
  const alphabet = "abcdefghijklmnopqrstuvwxyz234567";
  let bits = 0, value = 0; const raw: number[] = [];
  for (const ch of machineId) { const i = alphabet.indexOf(ch); if (i < 0) return false; value = (value << 5) | i; bits += 5; if (bits >= 8) { raw.push((value >>> (bits - 8)) & 0xff); bits -= 8; } }
  if (raw.length !== 32) return false;
  const key = createPublicKey({ key: Buffer.concat([Buffer.from("302a300506032b6570032100", "hex"), Buffer.from(raw)]), format: "der", type: "spki" });
  return verify(null, message, key, signature);
}
export function assert(cond: unknown, message: string): asserts cond { if (!cond) throw new Error(`conformance: ${message}`); }
const alive = (pid: number) => { try { process.kill(pid, 0); return true; } catch { return false; } };
type Info = { id: string; state: string; pid: number | null; error: string | null; version: string; contributes?: string[] };
type Report = { id: string; ok: boolean; state: string; served: string[]; pid: number | null; restarts: number; error: string | null; needs: string | null };
const listed = async (h: HostClient) => Object.fromEntries(((await h.call<{ plugins: Info[] }>("plugin.list")).plugins).map(p => [p.id, p]));
const doctor = async (h: HostClient, id: string) => (await h.call<{ reports: Report[] }>("plugin.doctor", { id })).reports[0]!;
/** Events arrive through a polled subscription, so wait for them instead of checking once. */
const eventually = async (seen: () => boolean, ms = 5000) => { const end = Date.now() + ms; while (!seen() && Date.now() < end) await Bun.sleep(50); return seen(); };
const codeOf = async (p: Promise<unknown>) => { try { await p; return "no error"; } catch (e) { return e instanceof HostError ? e.code : String(e); } };

/** Reconstruct overlap from every measured entry/exit, not a claimed maximum. */
export function assertPingReceipts(text: string, reentrant: boolean): void {
  assert(text.length <= 4096, "ping receipts are bounded");
  const rows = text.trim().split("\n").map(line => JSON.parse(line));
  assert(rows.length === 4, "exactly two entries and two exits are recorded");
  const active = new Set<number>(), entered = new Set<number>(), exited = new Set<number>();
  let maximum = 0;
  for (const [index, row] of rows.entries()) {
    assert(Object.keys(row).sort().join() === "active,phase,ping,seq", "receipt has fixed fields");
    assert(row.seq === index + 1 && (row.ping === 2 || row.ping === 3), "receipt sequence excludes warmup and is monotonic");
    if (row.phase === "enter") {
      assert(!entered.has(row.ping), "each measured request enters once");
      entered.add(row.ping); active.add(row.ping);
    } else {
      assert(row.phase === "exit" && active.has(row.ping) && !exited.has(row.ping), "each successful exit matches one active entry");
      assert(!reentrant || entered.size === 2, "both reentrant requests entered before either exited");
      active.delete(row.ping); exited.add(row.ping);
    }
    assert(row.active === active.size, "active receipt matches reconstructed event order");
    maximum = Math.max(maximum, active.size);
  }
  assert(active.size === 0 && entered.size === 2 && exited.size === 2, "both measured requests finish");
  assert(maximum === (reentrant ? 2 : 1), "event order proves the declared queue behavior");
}

function lifecycleCases(rust: boolean): ConformanceCase[] {
  const names = rust
    ? { good: "rust-good", slow: "rust-slow", crasher: "rust-crasher" } as const
    : { good: "good", slow: "slow", crasher: "crasher" } as const;
  const ids = { good: `fx-${names.good}`, slow: `fx-${names.slow}`, crasher: `fx-${names.crasher}`, claims: rust ? "fx-rust-claims" : "fx-claims" };
  const cases: ConformanceCase[] = [
    { name: "handshake checks identity, protocol major and served points", async run(t) {
      if (rust) t.install(names.good, { manifest: { id: ids.claims }, fixture: { claimContributes: ["diagnostic", "usage"] } });
      else t.install("claims");
      t.install(names.good, { manifest: { version: "9.9.9" } });
      const h = await t.host();
      await h.call("plugin.enable", { id: ids.claims, grant: true });
      const r = await doctor(h, ids.claims);
      assert(r.ok && r.served.join() === "diagnostic", `a claimed point the manifest lacks is not served (got ${r.served.join()})`);
      assert((await listed(h))[ids.good]?.version === "9.9.9", "the listing shows the manifest version");
    } },
    { name: "lazy start: list starts nothing, doctor starts the process", async run(t) {
      t.install(names.good);
      const h = await t.host();
      await h.call("plugin.enable", { id: ids.good, grant: true });
      assert((await listed(h))[ids.good]?.pid === null, "no pid before the first call");
      const r = await doctor(h, ids.good);
      assert(r.ok && r.pid !== null && alive(r.pid), "doctor starts the plugin and reports its pid");
      assert((await listed(h))[ids.good]?.state === "ready", "the plugin is ready after the first call");
    } },
    { name: "deadline: plugin_timeout, the process survives, a later ping works", async run(t) {
      t.install(names.slow);
      const h = await t.host();
      await h.call("plugin.enable", { id: ids.slow, grant: true });
      const t0 = Date.now(), first = await doctor(h, ids.slow);
      assert(!first.ok && /^plugin_timeout/.test(first.error ?? ""), `the slow ping reports plugin_timeout (got ${first.error})`);
      assert(Date.now() - t0 >= 4500 && Date.now() - t0 < 8000, "the deadline is about 5 s");
      assert(first.pid !== null && alive(first.pid), "the process survives a timeout");
      const second = await doctor(h, ids.slow);
      assert(second.ok && second.pid === first.pid, "a later ping on the same process works");
    } },
    { name: "crash and backoff: restarts, then failing after three crashes, enable clears", async run(t) {
      t.install(names.crasher);
      const h = await t.host();
      await h.call("plugin.enable", { id: ids.crasher, grant: true });
      const pids: number[] = [];
      for (let i = 0; i < 3; i++) { const r = await doctor(h, ids.crasher); assert(r.ok, `ping ${i + 1} works before the crash`); pids.push(r.pid!); await t.sleep(250); }
      assert(new Set(pids).size === 3, "each restart is a new process");
      const failing = await doctor(h, ids.crasher);
      assert(!failing.ok && failing.state === "failing" && failing.restarts === 3 && /3 failures within a minute/.test(failing.error ?? ""), `three crashes within a minute mark the plugin failing (got ${failing.state}: ${failing.error})`);
      assert(await eventually(() => h.events.some(e => e.type === "plugin" && (e.data as { state: string }).state === "failing")), "a plugin event announces the failing state");
      const states = h.events
        .filter(e => e.type === "plugin" && (e.data as { id: string }).id === ids.crasher)
        .map(e => (e.data as { state: string }).state);
      assert(states.at(-1) === "failing", "the last event for the crashed plugin is failing");
      const after = await h.call<{ state: string }>("plugin.enable", { id: ids.crasher, grant: true });
      assert(after.state === "idle", "enable clears failing");
      assert((await doctor(h, ids.crasher)).ok, "the plugin runs again after enable");
    } },
  ];
  return cases.map(c => ({ ...c, name: c.name + (rust ? " (rust)" : "") }));
}

function workflowCases(rust: boolean): ConformanceCase[] {
  const name = rust ? "rust-workflow" : "workflow";
  const id = `fx-${name}`;
  return [{
    name: "workflow definitions page through one workflow" + (rust ? " (rust)" : ""),
    async run(t) {
      t.install(name);
      const h = await t.host();
      const first = await h.call<{ id: string; state: string; workflows?: string[] }>("plugin.enable", { id });
      assert(first.state === "needs_grant" && first.workflows?.join() === "demo", "consent lists the contributed workflow");
      await h.call("plugin.enable", { id, grant: true });
      const entry = (await listed(h))[id];
      assert(entry !== undefined && (entry.contributes ?? []).includes("workflow"), "plugin.list shows the workflow contribution");
      const report = await doctor(h, id);
      assert(report.ok && report.served.includes("workflow"), `doctor serves workflow (got ${report.served.join()})`);
      // Enable kicks off async sync; wait until the definition is listed.
      const end = Date.now() + 10000;
      let found = false;
      while (Date.now() < end) {
        const listedWf = await h.call<{ id: string; version: number; origin: string }[]>("workflow.list", {});
        found = Array.isArray(listedWf) && listedWf.some(w => w.id === `${id}/demo` && w.version === 1 && w.origin === `plugin:${id}@1.0.0`);
        if (found) break;
        await t.sleep(50);
      }
      assert(found, "host sync stores the single workflow after paging both replies");
      await h.call("plugin.disable", { id });
      const afterDisable = await h.call<{ id: string; disabled?: boolean }[]>("workflow.list", {});
      assert(afterDisable.some(w => w.id === `${id}/demo` && w.disabled === true), "plugin.disable marks the contributed workflow disabled");
    },
  }];
}

function toolContributionCases(): ConformanceCase[] {
  const tool = (name: string) => ({ name, description: "Does a thing", inputSchema: { type: "object" } });
  const refusals: { name: string; id: string; manifest: Record<string, unknown>; reason: RegExp }[] = [
    { name: "a host range below 1.13.0", id: "fx-tools-old", manifest: { host: ">=1.12.0" }, reason: /sets host to >=1\.13\.0/ },
    { name: "fs.tree and a host range below 1.13.0", id: "fx-tree-old", manifest: { host: ">=1.12.0", contributes: {}, capabilities: [{ name: "fs.tree" }] }, reason: /fs\.tree capability sets host to >=1\.13\.0/ },
    { name: "a tool name with an underscore", id: "fx-tools-underscore", manifest: { contributes: { mcpTools: [tool("a_b")] } }, reason: /name/i },
    { name: "25 tools", id: "fx-tools-many", manifest: { contributes: { mcpTools: Array.from({ length: 25 }, (_, i) => tool(`t${String(i).padStart(2, "0")}`)) } }, reason: /24|too_big|at most/i },
    { name: "an MCP name over 64 characters", id: `fx-${"p".repeat(37)}`, manifest: { contributes: { mcpTools: [tool("t".repeat(20))] } }, reason: /64 characters/ },
    { name: "five skills", id: "fx-tools-skills", manifest: { contributes: { agentSkill: { skills: Array.from({ length: 5 }, (_, i) => ({ name: `s${i}x`, description: "d", file: "a.md" })) } } }, reason: /4|too_big|at most/i },
    { name: "a skill file outside the bundle", id: "fx-tools-escape", manifest: { contributes: { agentSkill: { skills: [{ name: "esc", description: "d", file: "../x.md" }] } } }, reason: /bundle/ },
    { name: "a canvas kind without a title", id: "fx-tools-notitle", manifest: { contributes: { canvasCheck: { kind: { id: "design" } } } }, reason: /title|invalid/i },
    { name: "a hand-off tool the manifest does not declare", id: "fx-tools-handoff", manifest: { contributes: { canvasCheck: { kind: { id: "design", title: "Design", handoffTool: "missing" } } } }, reason: /not declared in contributes\.mcpTools/ },
    { name: "a start workflow of another plugin", id: "fx-tools-flow", manifest: { contributes: { canvasCheck: { kind: { id: "design", title: "Design", startWorkflow: "other-plugin/feature" } } } }, reason: /workflow of this plugin/ },
    { name: "an input schema whose root is not an object", id: "fx-tools-schema", manifest: { contributes: { mcpTools: [{ ...tool("echo"), inputSchema: { type: "string" } }] } }, reason: /root is type/ },
  ];
  return [{
    name: "tool, command, canvas check and skill contributions are valid and ask for no consent",
    async run(t) {
      t.install("tools");
      const h = await t.host();
      const asked = await h.call<{ id: string; state: string; needs?: string[]; workflows?: string[] }>("plugin.enable", { id: "fx-tools" });
      assert(asked.state === "needs_grant" && (asked.needs ?? []).length === 0 && asked.workflows === undefined, "consent lists nothing for the new contributions");
      await h.call("plugin.enable", { id: "fx-tools", grant: true });
      const entry = (await listed(h))["fx-tools"];
      assert(entry !== undefined && ["mcpTools", "commands", "canvasCheck", "agentSkill"].every(point => (entry.contributes ?? []).includes(point)), "plugin.list shows the four contributions");
      const report = await doctor(h, "fx-tools");
      assert(report.ok, `the plugin starts and answers (got ${report.state}: ${report.error})`);
    },
  }, {
    name: "the example tools plugin starts, and its tools are closed to a planner the person has not allowed",
    async run(t) {
      await installExampleTools(t.pluginsDir);
      const h = await t.host();
      const asked = await h.call<{ state: string; needs?: string[] }>("plugin.enable", { id: EXAMPLE_TOOLS });
      assert(asked.state === "needs_grant" && asked.needs?.join() === "fs.tree", "consent names the directory capability");
      await h.call("plugin.enable", { id: EXAMPLE_TOOLS, grant: true });
      const report = await doctor(h, EXAMPLE_TOOLS);
      assert(report.ok && ["mcpTools", "commands"].every(point => report.served.includes(point)), `the plugin serves its tools and commands (got ${report.error ?? report.served})`);
      // A host without a service refuses each call; one with a service sees a planner, whom nobody has allowed.
      const call = { plugin: EXAMPLE_TOOLS, tool: "echo", input: { text: "hi" } };
      assert(await codeOf(h.call("plugin.tool.call", call)) === "not_allowed", "a planner's tool call is refused");
      assert(await codeOf(h.call("plugin.tool.allow", { plugin: EXAMPLE_TOOLS, allow: true })) === "not_allowed", "a client that is not the person cannot allow it");
      assert(await codeOf(h.call("plugin.tool.call", call)) === "not_allowed", "the refused opt-in changed nothing");
      assert(await codeOf(h.call("plugin.tool.call", { ...call, caller: { kind: "user" } })) === "invalid_input", "a request cannot name its caller");
      const tools = await h.call<{ tools: unknown[] }>("plugin.tool.list").then(r => r.tools, e => e instanceof HostError && e.code === "not_allowed" ? [] : [e]);
      assert(tools.length === 0, "a planner sees no tools");
    },
  }, ...refusals.map(r => ({
    name: `a manifest with ${r.name} is refused`,
    async run(t: CaseContext) {
      t.install("tools", { manifest: { id: r.id, ...r.manifest } });
      const h = await t.host();
      const entry = (await listed(h))[r.id];
      assert(entry?.state === "refused", `${r.name} is refused (got ${entry?.state})`);
      assert(r.reason.test(entry.error ?? ""), `the refusal names the reason (got ${entry.error})`);
      assert(await codeOf(h.call("plugin.enable", { id: r.id, grant: true })) === "plugin_refused", "enable on a refused plugin returns plugin_refused");
    },
  }))];
}

export const CASES: ConformanceCase[] = [
  ...toolContributionCases(),
  ...workflowCases(false),
  ...workflowCases(true),
  { name: "executor availability fake stays lazy and serves only the staged direct point", async run(t) {
    t.install("executor");
    const h=await t.host();
    await h.call("plugin.enable",{id:"fx-executor",grant:true});
    assert((await listed(h))["fx-executor"]?.pid===null,"fake executor remains lazy at listing");
    const r=await doctor(h,"fx-executor");
    assert(r.ok&&r.served.includes("executor"),"fake executor handshakes without running an attempt");
  } },
  { name: "an installed host runner is refused: only the bundled pacer-ssh serves the SSH point", async run(t) {
    t.install("host-runner");
    const h=await t.host();
    const entry=(await listed(h))["fx-host-runner"];
    assert(entry?.state==="refused"&&/only the bundled pacer-ssh/.test(entry.error??""),"an installed hostRunner contributor is refused with the reason");
    assert(entry.pid===null,"a refused host runner never starts");
    assert(await codeOf(h.call("plugin.enable",{id:"fx-host-runner",grant:true}))==="plugin_refused","enable on an installed host runner returns plugin_refused");
  } },
  {
 name: 'bundled usage discovery refuses an installed canonical-id shadow',
 async run(t) {
  t.install('shadow');
  const h = await t.host();
  const listed = await h.call<{plugins:{id:string;bundled:boolean;version:string;state:string;contributes:string[];pid:number|null}[]}>('plugin.list');
  const matches=listed.plugins.filter(p=>p.id==='pacer-usage');
  assert(matches.length===1,'one canonical usage id is public');
  const entry=matches[0]!;
  assert(entry.bundled && entry.version!=='9.9.9' && entry.state!=='refused','installed shadow cannot replace or refuse the bundle');
  assert(entry.contributes.includes('usage') && entry.pid===null,'usage is discovered without starting the lazy child');
  assert(!listed.plugins.some(p=>p.id.includes('pacer-usage@')),'no synthetic installed alias');
  const {reports}=await h.call<{reports:{id:string;ok:boolean;served:string[]}[]}>('plugin.doctor',{id:'pacer-usage'});
  assert(reports.length===1 && reports[0]!.ok && reports[0]!.served.includes('usage'),'the actual bundled usage child remains healthy');
  const log=readFileSync(join(t.home,'.pacer','logs','plugins','pacer-usage.log'),'utf8');
  assert(log.includes('[refused] installed folder shadows the bundled plugin pacer-usage'),'canonical installed folder refusal is logged');
 }
},
  { name: "discovery and listing", async run(t) {
    for (const f of ["good", "old-protocol", "bad-manifest", "mismatch"] as const) t.install(f);
    const h = await t.host(), by = await listed(h);
    assert(by["fx-good"]?.state === "needs_grant", "an installed plugin without a grant is needs_grant");
    assert(by["fx-old"]?.state === "refused" && /\^0/.test(by["fx-old"].error ?? ""), "a host range mismatch is refused with the range");
    assert(by["fx-bad"]?.state === "refused" && /JSON/.test(by["fx-bad"].error ?? ""), "a broken manifest is refused with the reason");
    assert(by["fx-mismatch"]?.state === "refused" && /fx-other/.test(by["fx-mismatch"].error ?? ""), "an id that differs from the folder is refused");
    assert(await codeOf(h.call("plugin.enable", { id: "fx-old", grant: true })) === "plugin_refused", "enable on a refused plugin returns plugin_refused");
    assert(await codeOf(h.call("plugin.doctor", { id: "nope" })) === "unknown_plugin", "unknown ids return unknown_plugin");
  } },
  ...lifecycleCases(false),
  ...lifecycleCases(true),
  { name: "capability denial: undeclared calls are refused, declared ones answer", async run(t) {
    t.install("good"); t.install("undeclared"); t.install("over-privileged");
    writeFileSync(join(t.home, ".pacer", "strategy.yaml"), "planner: claude-code\nproviders:\n  claude-code: {}\nplugins:\n  config:\n    fx-good: { region: eu }\n");
    const h = await t.host();
    for (const id of ["fx-good", "fx-undeclared", "fx-over"]) await h.call("plugin.enable", { id, grant: true });
    assert((await doctor(h, "fx-good")).ok, "a declared config.get answers");
    const denied = await doctor(h, "fx-undeclared");
    assert(!denied.ok && /^capability_denied/.test(denied.error ?? ""), `an undeclared capability is refused (got ${denied.error})`);
    const unimplemented = await doctor(h, "fx-over");
    assert(!unimplemented.ok && /^capability_denied/.test(unimplemented.error ?? ""), "a declared but unavailable capability is refused without side effects");
  } },
  { name: "identity.sign: declared purpose signs and verifies; undeclared purpose is refused", async run(t) {
    const dir = t.install("identity-sign");
    t.install("identity-sign", { manifest: { id: "fx-identity-sign-other" }, fixture: { capabilityParams: { purpose: "other", payload: "Y29uZm9ybWFuY2U=" }, capabilityResultFile: undefined } });
    const h = await t.host();
    for (const id of ["fx-identity-sign", "fx-identity-sign-other"]) await h.call("plugin.enable", { id, grant: true });
    const signed = await doctor(h, "fx-identity-sign");
    assert(signed.ok, `a declared purpose signs (got ${signed.error})`);
    const r = JSON.parse(readFileSync(join(dir, "capability-result.json"), "utf8")) as { signature: string; machineId: string };
    const message = Buffer.concat([Buffer.from("pacer-machine-sig/v1\0fx-identity-sign\0conformance\0", "latin1"), Buffer.from("conformance")]);
    assert(machineVerifies(r.machineId, message, Buffer.from(r.signature, "base64")), "the signature verifies under the domain-separated format with the machine id's key");
    assert(!machineVerifies(r.machineId, Buffer.concat([Buffer.from("pacer-machine-sig/v1\0other\0conformance\0", "latin1"), Buffer.from("conformance")]), Buffer.from(r.signature, "base64")), "the signature is bound to the plugin id");
    const refused = await doctor(h, "fx-identity-sign-other");
    assert(!refused.ok && /^capability_denied/.test(refused.error ?? ""), `an undeclared purpose is refused (got ${refused.error})`);
  } },
  { name: "pairing: a plugin contributing pairing receives pairing.start and its {accepted} result is validated", async run(t) {
    const peer = "a".repeat(26);
    mkdirSync(join(t.home, ".pacer", "discovery"), { recursive: true, mode: 0o700 });
    writeFileSync(join(t.home, ".pacer", "discovery", "state.json"), JSON.stringify({ rev: 1, networksRev: 0, networks: {}, silenced: {}, prompts: [],
      seen: { [peer]: { discoveryId: peer, name: "studio", version: "1.0.0", hints: "port=7", network: "", firstSeen: 1, lastSeen: 1 } } }), { mode: 0o600 });
    const dir = t.install("pairing");
    const bogus = t.install("pairing", { manifest: { id: "fx-pairing-bogus" }, fixture: { pairingResult: { bogus: 1 } } });
    t.install("pairing", { manifest: { id: "fx-pairing-nocap", capabilities: [] } });
    const h = await t.host(), by = await listed(h);
    assert(by["fx-pairing-nocap"]?.state === "refused" && /net\.p2p/.test(by["fx-pairing-nocap"].error ?? ""), "contributes.pairing without net.p2p is refused");
    const pair = () => h.call<{ ok: true; pairing: { handedOver: boolean; plugin?: string } }>("discovery.respond", { discoveryId: peer, action: "pair" });
    await h.call("plugin.enable", { id: "fx-pairing-bogus", grant: true });
    assert((await pair()).pairing.handedOver === false, "an invalid pairing.start result is not handed over");
    assert(JSON.parse(readFileSync(join(bogus, "pairing-start.json"), "utf8")).discoveryId === peer, "the invalid plugin was asked");
    await h.call("plugin.enable", { id: "fx-pairing", grant: true });
    const r = await pair();
    assert(r.pairing.handedOver && r.pairing.plugin === "fx-pairing", `an accepting plugin takes Pair (got ${JSON.stringify(r.pairing)})`);
    const got = JSON.parse(readFileSync(join(dir, "pairing-start.json"), "utf8"));
    assert(JSON.stringify(got) === JSON.stringify({ discoveryId: peer, name: "studio", hints: "port=7" }), `pairing.start carries the sanitized discovery id, name and hints (got ${JSON.stringify(got)})`);
  } },
  { name: "grants: needs_grant until granted, and again when a version asks for more", async run(t) {
    const dir = t.install("good");
    const h = await t.host();
    const first = await h.call<{ state: string; needs?: string[] }>("plugin.enable", { id: "fx-good" });
    assert(first.state === "needs_grant" && first.needs?.join() === "log,config.get", "enable without grant returns the capability set");
    assert((await h.call<{ state: string }>("plugin.enable", { id: "fx-good", grant: true })).state === "idle", "enable with grant records it");
    const m = JSON.parse(readFileSync(join(dir, "pacer-plugin.json"), "utf8"));
    writeFileSync(join(dir, "pacer-plugin.json"), JSON.stringify({ ...m, version: "1.1.0", capabilities: [...m.capabilities, { name: "net.http" }] }));
    assert((await listed(h))["fx-good"]?.state === "needs_grant", "a version asking for more drops back to needs_grant");
    writeFileSync(join(dir, "pacer-plugin.json"), JSON.stringify({ ...m, version: "1.1.0" }));
    assert((await listed(h))["fx-good"]?.state === "idle", "a version with the same capabilities stays enabled");
  } },
  { name: "serialisation: one call at a time unless reentrant", async run(t) {
    t.install("serial", { fixture: { pingProbe: "serial" } });
    t.install("reentrant", { fixture: { pingProbe: "barrier" } });
    const h = await t.host();
    for (const id of ["fx-serial", "fx-reentrant"]) {
      await h.call("plugin.enable", { id, grant: true });
      const warmup = await doctor(h, id);
      assert(warmup.ok && warmup.pid !== null, `${id} warmup succeeds`);
      const reports = await Promise.all([doctor(h, id), doctor(h, id)]);
      assert(reports.every(report => report.ok && report.pid === warmup.pid), `${id} both measured calls finish on the warmed process (got ${reports.map(report => report.error).join()})`);
      const receipts = readFileSync(join(t.pluginsDir, id, "ping-receipts.jsonl"), "utf8");
      assertPingReceipts(receipts, id === "fx-reentrant");
    }
    const log = (id: string) => readFileSync(join(t.home, ".pacer", "logs", "plugins", `${id}.log`), "utf8");
    assert(await eventually(() => ["fx-serial", "fx-reentrant"].every(id => log(id).includes("ping 3"))), "both measured ping logs arrive");
    assert(!log("fx-serial").includes("active pings 2"), "non-reentrant pings run one at a time");
    assert(await eventually(() => log("fx-reentrant").includes("active pings 2")), "reentrant pings overlap");
  } },
  { name: "logs: stderr lands in the plugin log file, never on stdout", async run(t) {
    t.install("good");
    const h = await t.host();
    await h.call("plugin.enable", { id: "fx-good", grant: true });
    assert((await doctor(h, "fx-good")).ok, "ping ok");
    const log = join(t.home, ".pacer", "logs", "plugins", "fx-good.log");
    const end = Date.now() + 3000; while (Date.now() < end && !/ping 1/.test(readFileSync(log, "utf8"))) await t.sleep(20);
    assert(/\[stderr\] fixture fx-good: ping 1/.test(readFileSync(log, "utf8")), "stderr line is in the log file");
    assert(await codeOf(h.call("hello", { protocol: 3 })) === "no error", "the host's stdout stayed valid JSON-RPC");
  } },
  { name: "shutdown: closing the host terminates its plugins", async run(t) {
    t.install("good");
    const h = await t.host();
    await h.call("plugin.enable", { id: "fx-good", grant: true });
    const pid = (await doctor(h, "fx-good")).pid!;
    await h.close();
    const end = Date.now() + 5000; while (Date.now() < end && alive(pid)) await t.sleep(50);
    assert(!alive(pid), "the plugin process is gone after the host exits");
  } },
  ...(["task","activity"] as const).map(eventType=>({name:`observations: ${eventType} callback task reads work without public subscribe`,async run(t:CaseContext){
    t.install("observations");
    writeFileSync(join(t.home,".pacer","strategy.yaml"),`planner: claude-code\nproviders: {claude-code: {}}\nplugins:\n  config:\n    fx-observations:\n      types: [${eventType}]\n`);
    const taskId="t-20261026-010203-abcd",pacerHome=join(t.home,".pacer");
    // Persisted task JSON is the existing compatibility fixture format; all reads
    // and event production below use the host's public protocol, not its registry.
    mkdirSync(join(pacerHome,"tasks"),{recursive:true});
    writeFileSync(join(pacerHome,"tasks",taskId+".json"),JSON.stringify({id:taskId,rev:1,createdAt:1,state:"queued",kind:null,requestedExecutor:null,timeoutS:60,attempts:[],brief:{goal:"observation fixture",repo:t.home}}));
    const h=await t.host({subscribe:false});
    await h.call("plugin.enable",{id:"fx-observations",grant:true});
    assert((await listed(h))["fx-observations"]!.pid===null,"enable remains metadata-only");
    const report=await doctor(h,"fx-observations");assert(report.ok,"actual doctor establishes generation observations");
    await h.call("task.stop",{id:taskId});
    if(eventType==="task")await t.publishTaskEvent(taskId);
    const log=join(pacerHome,"logs","plugins","fx-observations.log");
    assert(await eventually(()=>{try{return readFileSync(log,"utf8").includes(`"id":"${taskId}"`);}catch{return false;}}),"callback receives task event and reads task after bootstrap call settled");
    const text=readFileSync(log,"utf8");assert(text.includes(`"type":"${eventType}"`)&&text.includes('"hasEffects":false'),"callback uses isolated read-only client");
    assert(h.events.length===0,"host client did not subscribe to public events");
    // An owner door reports no pid (ADR 0027); the child records its own.
    const pid=report.pid??Number(readFileSync(join(t.pluginsDir,"fx-observations","pid"),"utf8"));assert(alive(pid),"the observation process outlives the bootstrap call");
    await h.close();assert(await eventually(()=>!alive(pid)),"closing host retires observation process and timer");
  }})),
];

export const strategyText = "planner: claude-code\nproviders:\n  claude-code: {}\n";
export function prepareHome(home: string): string { mkdirSync(join(home, ".pacer", "plugins"), { recursive: true }); writeFileSync(join(home, ".pacer", "strategy.yaml"), strategyText); return join(home, ".pacer", "plugins"); }
