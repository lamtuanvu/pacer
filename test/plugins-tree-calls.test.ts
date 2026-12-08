import { expect, test } from "bun:test";
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { relayOwner } from "./fixtures/native-owner-relay";
import { treeCalls } from "./fixtures/tree-calls";
import { fakeCtx, tmpDir } from "./helpers";

function home(flag: boolean) {
  const home = tmpDir(), pacerHome = join(home, ".pacer"), socket = join(pacerHome, "run", "host.sock");
  mkdirSync(join(pacerHome, "run"), { recursive: true, mode: 0o700 });
  return { ctx: fakeCtx({ home, pacerHome, env: { PATH: process.env.PATH, ...(flag ? { PACER_HOST_SOCKET: socket } : {}) } }), socket };
}
const line = (seen: unknown[], label: string, method?: string) => (seen as unknown[][]).find(entry => entry[0] === label && (!method || entry[1] === method));

// `native_tree_calls.rs` runs the same calls through the Rust owner.
for (const order of [["a", "b"], ["b", "a"]]) test(`two overlapping calls of one plugin (${order[0]} started first) cannot use each other's trees, nor a tree whose call ended`, async () => {
  const { seen, made } = await treeCalls(home(false).ctx, order);
  expect((seen as unknown[][]).slice(0, 2)).toEqual([["roots", 1, "a", "read-write", "a"], ["roots", 1, "b", "read", "b"]]);
  const other = ["read", ["capability_denied", "that directory was not granted to this call"]];
  for (const label of ["a with b's tree", "b with a's tree", "a's tree after its call, from b"]) expect(line(seen, label)).toEqual([label, ...other]);
  for (const name of ["a", "b"]) expect(line(seen, `${name} after its call`)).toEqual([`${name} after its call`, "refused"]);
  for (const name of ["a", "b"]) {
    expect(line(seen, `${name} own`, "read")).toEqual([`${name} own`, "read", { base64: Buffer.from(`file of ${name}`).toString("base64"), size: 9, mtimeMs: 0 }]);
    for (const path of ["../outside", ".git/config", "link/secret"]) expect(line(seen, `${name} ${path}`)![2]).toMatchObject(["capability_denied", expect.any(String)]);
    expect(line(seen, `${name} big`)![2]).toMatchObject(["invalid_input", expect.any(String)]);
  }
  expect(line(seen, "b own", "write")![2]).toEqual(["capability_denied", "that directory was granted read-only"]);
  expect(made).toEqual(["a"]);
  expect(seen.at(-1)).toEqual(["roots", "capability_denied", "no directory was granted to this call"]);
});

test("a native owner's calls get the same answers from Core, which the owner is never issued trees for", async () => {
  const off = await treeCalls(home(false).ctx, ["a"]);
  const { ctx, socket } = home(true);
  const relay = await relayOwner(socket);
  try {
    const on = await treeCalls(ctx, ["a"]);
    expect(on.seen.slice(0, -1)).toEqual(off.seen.slice(0, -1));
    expect(on.made).toEqual(["a"]);
    expect(relay.calls.map(call => call.coreMethods.includes("capability.fs.tree.write"))).toEqual([true, false]);
    expect(relay.refused).toEqual(["capability.fs.tree.roots"]);
    for (const call of relay.calls) expect(JSON.stringify(call.authority)).not.toContain("trees");
  } finally { await relay.close(); }
});
