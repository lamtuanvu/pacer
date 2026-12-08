import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { crateContentHash, pluginCrateFolders, publishPluginCrates } from "../scripts/release/crates";

test("independent crate versions ignore generated VCS and lock metadata but detect source changes", async () => {
  const archive = async (sha: string, source: string) => new Bun.Archive({
    "pacer-plugin-0.1.0/.cargo_vcs_info.json": JSON.stringify({ git: { sha1: sha } }),
    "pacer-plugin-0.1.0/Cargo.lock": sha,
    "pacer-plugin-0.1.0/Cargo.toml": '[package]\nname="pacer-plugin"\nversion="0.1.0"\n',
    "pacer-plugin-0.1.0/src/lib.rs": source,
  }, { compress: "gzip" }).bytes();
  const first = await crateContentHash(await archive("a", "source"));
  expect(await crateContentHash(await archive("b", "source"))).toBe(first);
  expect(await crateContentHash(await archive("b", "changed"))).not.toBe(first);
});

test("the independent protocol crates publish before the SDK that depends on all of them", () => {
  const root = join(import.meta.dir, "..");
  const manifest = (folder: string) => Bun.TOML.parse(readFileSync(join(root, "crates", folder, "Cargo.toml"), "utf8")) as { package: { name: string; version: string; publish?: boolean }; dependencies?: Record<string, unknown> };
  expect(pluginCrateFolders).toEqual(["plugin-decision-protocol", "plugin-agent-session-protocol", "plugin-install-protocol", "plugin-hosts-protocol", "plugin-exec-protocol", "plugin-assistant-protocol", "plugin-workflow-protocol", "plugin-contribution-protocol", "plugin-protocol", "plugin-sdk"]);
  const names = pluginCrateFolders.map(folder => manifest(folder).package.name);
  for (const [index, folder] of pluginCrateFolders.entries()) {
    const { package: metadata, dependencies = {} } = manifest(folder);
    expect(metadata.publish).toBe(true);
    for (const dependency of Object.keys(dependencies).filter(name => names.includes(name))) expect(names.indexOf(dependency)).toBeLessThan(index);
  }
  const protocols = names.slice(0, -1);
  for (const folder of pluginCrateFolders.slice(0, -1)) expect(Object.keys(manifest(folder).dependencies ?? {}).filter(name => names.includes(name))).toEqual([]);
  expect(Object.keys(manifest("plugin-sdk").dependencies ?? {})).toEqual(expect.arrayContaining(protocols));
  // Every crate the SDK depends on by path must publish first, or `cargo package` cannot resolve it.
  const sdkPathDeps = Object.entries((manifest("plugin-sdk").dependencies ?? {}) as Record<string, { path?: string }>).filter(([, spec]) => typeof spec === "object" && spec.path).map(([name]) => name);
  expect(protocols).toEqual(expect.arrayContaining(sdkPathDeps));
});

test("protocol area crate archives hash like the other plugin crates", async () => {
  for (const name of ["pacer-plugin-decision-protocol", "pacer-plugin-agent-session-protocol", "pacer-plugin-install-protocol"]) {
    const bytes = await new Bun.Archive({ [`${name}-0.1.0/Cargo.toml`]: `[package]\nname="${name}"\n`, [`${name}-0.1.0/src/lib.rs`]: "source" }, { compress: "gzip" }).bytes();
    expect(await crateContentHash(bytes)).toMatch(/^[0-9a-f]{64}$/);
  }
});

test("plugin crate publishing packages and publishes protocol before the SDK", async () => {
  const calls: string[] = [];
  await publishPluginCrates({
    crates: [{ name: "pacer-plugin-protocol", version: "0.1.0" }, { name: "pacer-plugin", version: "0.1.0" }],
    package: async crate => { calls.push(`package ${crate.name}`); return "a".repeat(64); },
    publishedChecksum: async () => null,
    dryRun: async crate => { calls.push(`dry-run ${crate.name}`); },
    publish: async crate => { calls.push(`publish ${crate.name}`); },
  });
  expect(calls).toEqual(["package pacer-plugin-protocol", "dry-run pacer-plugin-protocol", "publish pacer-plugin-protocol", "package pacer-plugin", "dry-run pacer-plugin", "publish pacer-plugin"]);
});

test("publishing retries accept identical archives and refuse immutable version conflicts", async () => {
  for (const same of [true, false]) {
    let uploads = 0;
    const run = () => publishPluginCrates({
      crates: [{ name: "pacer-plugin-protocol", version: "0.1.0" }],
      package: async () => "a".repeat(64),
      publishedChecksum: async () => (same ? "a" : "b").repeat(64),
      dryRun: async () => { throw Error("published crate must not need dry-run"); },
      publish: async () => { uploads++; },
    });
    if (same) await run();
    else await expect(run()).rejects.toThrow("different bytes");
    expect(uploads).toBe(0);
  }
});

test("a failed protocol publication prevents SDK packaging and publication", async () => {
  const packages: string[] = [];
  await expect(publishPluginCrates({
    crates: [{ name: "pacer-plugin-protocol", version: "0.1.0" }, { name: "pacer-plugin", version: "0.1.0" }],
    package: async c => { packages.push(c.name); return "a".repeat(64); },
    publishedChecksum: async () => null,
    dryRun: async () => {},
    publish: async () => { throw Error("registry refused"); },
  })).rejects.toThrow("registry refused");
  expect(packages).toEqual(["pacer-plugin-protocol"]);
});


test("SDK registry dry-run failure preserves published protocol and prevents SDK upload", async () => {
  const calls: string[] = [];
  await expect(publishPluginCrates({
    crates: [{ name: "pacer-plugin-protocol", version: "0.1.0" }, { name: "pacer-plugin", version: "0.1.0" }],
    package: async crate => { calls.push(`package ${crate.name}`); return "a".repeat(64); },
    publishedChecksum: async () => null,
    dryRun: async crate => { calls.push(`dry-run ${crate.name}`); if (crate.name === "pacer-plugin") throw Error("SDK registry dependency unavailable"); },
    publish: async crate => { calls.push(`publish ${crate.name}`); },
  })).rejects.toThrow("SDK registry dependency unavailable");
  expect(calls).toEqual(["package pacer-plugin-protocol", "dry-run pacer-plugin-protocol", "publish pacer-plugin-protocol", "package pacer-plugin", "dry-run pacer-plugin"]);
});

test("independent protocol dry-run refusal prevents all uploads and SDK packaging", async () => {
 const calls: string[]=[];
 await expect(publishPluginCrates({crates:[{name:"pacer-plugin-protocol",version:"0.1.0"},{name:"pacer-plugin",version:"0.1.0"}],package:async c=>{calls.push(`package ${c.name}`);return "a".repeat(64)},publishedChecksum:async()=>null,dryRun:async c=>{calls.push(`dry ${c.name}`);throw Error("protocol refusal")},publish:async c=>{calls.push(`publish ${c.name}`)}})).rejects.toThrow("protocol refusal");
 expect(calls).toEqual(["package pacer-plugin-protocol","dry pacer-plugin-protocol"]);
});

test("release graph packages every independent area before the SDK", async () => {
  const { readFileSync } = await import("node:fs");
  const metadata = pluginCrateFolders.map(folder => Bun.TOML.parse(readFileSync(new URL(`../crates/${folder}/Cargo.toml`, import.meta.url), "utf8")) as { package: { name: string; version: string; publish: boolean }; dependencies: Record<string, unknown> });
  // A crate whose published bytes change needs its own version bump; the SDK pins each area's current version.
  const versions: Record<string, string> = {
    "pacer-plugin-decision-protocol": "0.4.0",
    "pacer-plugin-agent-session-protocol": "0.4.0",
    "pacer-plugin-install-protocol": "0.4.0",
    "pacer-plugin-hosts-protocol": "0.4.0",
    "pacer-plugin-exec-protocol": "0.4.0",
    "pacer-plugin-assistant-protocol": "0.5.0",
    "pacer-plugin-workflow-protocol": "0.3.0",
    "pacer-plugin-contribution-protocol": "0.1.0",
    "pacer-plugin-protocol": "0.6.0",
    "pacer-plugin": "0.7.0",
  };
  for (const item of metadata) expect(item.package).toMatchObject({ version: versions[item.package.name], publish: true });
  const sdk = metadata.at(-1)!;
  for (const item of metadata.slice(0, -1)) expect(sdk.dependencies[item.package.name]).toMatchObject({ version: item.package.version });
  expect(sdk.dependencies["pacer-plugin-policy-protocol"]).toBeUndefined();
  const calls: string[] = [];
  await expect(publishPluginCrates({
    crates: metadata.map(item => ({ name: item.package.name, version: item.package.version })),
    package: async item => { calls.push(item.name); return "a".repeat(64); },
    publishedChecksum: async () => null,
    dryRun: async item => { if (item.name === "pacer-plugin-install-protocol") throw Error("install refused"); },
    publish: async () => {},
  })).rejects.toThrow("install refused");
  expect(calls).toEqual(["pacer-plugin-decision-protocol", "pacer-plugin-agent-session-protocol", "pacer-plugin-install-protocol"]);
});

test("the archive check accepts every crate in the publish list", async () => {
  // The archive path allowlist is separate from the publish list; a crate missing from it fails the release at packaging.
  for (const folder of pluginCrateFolders) {
    const { package: metadata } = Bun.TOML.parse(readFileSync(join(import.meta.dir, "..", "crates", folder, "Cargo.toml"), "utf8")) as { package: { name: string; version: string } };
    const root = `${metadata.name}-${metadata.version}`;
    const bytes = await new Bun.Archive({ [`${root}/Cargo.toml`]: `[package]\nname="${metadata.name}"\n`, [`${root}/src/lib.rs`]: "source" }, { compress: "gzip" }).bytes();
    expect(await crateContentHash(bytes)).toMatch(/^[0-9a-f]{64}$/);
  }
});

test("new publishable area archives use the same bounded canonical content checks", async () => {
  for (const name of ["pacer-plugin-decision-protocol", "pacer-plugin-agent-session-protocol", "pacer-plugin-install-protocol", "pacer-plugin-hosts-protocol", "pacer-plugin-exec-protocol", "pacer-plugin-assistant-protocol"]) {
    const bytes = await new Bun.Archive({
      [`${name}-0.2.0/Cargo.toml`]: `[package]\nname="${name}"\nversion="0.2.0"\n`,
      [`${name}-0.2.0/src/lib.rs`]: "pub struct Distinct;",
    }, { compress: "gzip" }).bytes();
    expect(await crateContentHash(bytes)).toMatch(/^[0-9a-f]{64}$/);
  }
  const privateArea = await new Bun.Archive({ "pacer-plugin-policy-protocol-0.0.0/Cargo.toml": "private", "pacer-plugin-policy-protocol-0.0.0/src/lib.rs": "private" }, { compress: "gzip" }).bytes();
  await expect(crateContentHash(privateArea)).rejects.toThrow("Invalid plugin crate archive path");
});

test("SDK facade re-exports the hosts, execution and assistant areas", () => {
  const sdk = readFileSync(new URL("../crates/plugin-sdk/src/lib.rs", import.meta.url), "utf8");
  expect(sdk).toContain("pub use pacer_plugin_exec_protocol::*;");
  expect(sdk).toContain("pub use pacer_plugin_hosts_protocol::*;");
  expect(sdk).toContain("pub use pacer_plugin_assistant_protocol::*;");
});
