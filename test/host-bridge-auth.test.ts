import { afterEach, expect, test } from "bun:test";
import { randomBytes } from "node:crypto";
import { mkdirSync } from "node:fs";
import { createServer, type Server, type Socket } from "node:net";
import { join } from "node:path";
import { callNativeOwner, heldOwnerKey, holdOwnerKey, type NativeOwnerCall } from "../src/plugins/host-bridge";
import { authed, ownerKey, useOwnerKey } from "./fixtures/owner-auth";
import { tmpDir } from "./helpers";

// Core's side of the owner credential (#918): read from the stdin secrets frame at
// startup (test/core-secrets-frame.test.ts), proven on every connection, never sent
// to an owner that cannot prove it.

const servers: Server[] = [];
/** Server-side sockets that never end on their own; `server.close()` waits for them. */
const peers: Socket[] = [];
afterEach(async () => {
  for (const peer of peers.splice(0)) peer.destroy();
  for (const server of servers.splice(0)) await new Promise(done => server.close(done));
});

async function listen(handler: (socket: Socket) => void): Promise<{ path: string; connections: () => number }> {
  const run = join(tmpDir(), "run");
  mkdirSync(run, { recursive: true, mode: 0o700 });
  const path = join(run, "host.sock");
  let connections = 0;
  const server = createServer(socket => { connections++; handler(socket); });
  servers.push(server);
  await new Promise<void>(done => server.listen(path, done));
  return { path, connections: () => connections };
}

const call: NativeOwnerCall = {
  id: "fx", method: "diagnostic.ping", params: {}, spawn: {}, authority: {},
  scopeRoots: { home: "/h", pacerHome: "/h/.pacer", accountHome: null },
};

/** Every line the stand-in receives, until Core closes. */
function record(socket: Socket, seen: string[], reply?: (line: string) => string | undefined) {
  let text = "";
  socket.on("error", () => {});
  socket.on("data", data => {
    text += data.toString("utf8");
    for (let cut = text.indexOf("\n"); cut >= 0; cut = text.indexOf("\n")) {
      const line = text.slice(0, cut);
      text = text.slice(cut + 1);
      seen.push(line);
      const answer = reply?.(line);
      if (answer !== undefined) socket.write(answer + "\n");
    }
  });
}

test("without a credential Core never dials the owner", async () => {
  holdOwnerKey("not-a-key");
  const owner = await listen(socket => socket.destroy());
  await expect(callNativeOwner(owner.path, call)).rejects.toMatchObject({
    code: "plugin_unavailable", message: "native process owner credential is missing", hint: "Restart the pacer service.",
  });
  expect(owner.connections()).toBe(0);
});

test("Core sends no proof and no call to an owner that cannot prove the credential", async () => {
  useOwnerKey();
  const seen: string[] = [];
  let closed!: () => void;
  const hungUp = new Promise<void>(done => { closed = done; });
  const impostor = await listen(socket => {
    socket.on("close", () => closed());
    record(socket, seen, line => {
      const challenge = JSON.parse(line);
      return JSON.stringify({ jsonrpc: "2.0", id: challenge.id, result: { nonce: "11".repeat(32), proof: "22".repeat(32) } });
    });
  });
  await expect(callNativeOwner(impostor.path, call)).rejects.toMatchObject({
    code: "plugin_unavailable", message: expect.stringContaining("failed authentication"),
  });
  await hungUp;
  expect(seen.length).toBe(1);
  expect(JSON.parse(seen[0]!)).toMatchObject({ id: "auth", method: "_host.auth", params: { nonce: expect.stringMatching(/^[0-9a-f]{64}$/) } });
});

test("a call aborted before the owner proves the credential fails at once and is never sent", async () => {
  useOwnerKey();
  const seen: string[] = [];
  const run = join(tmpDir(), "run");
  mkdirSync(run, { recursive: true, mode: 0o700 });
  const path = join(run, "host.sock");
  // Keeps the connection open after Core shuts its write side, and never answers the challenge.
  const silent = createServer({ allowHalfOpen: true }, socket => { peers.push(socket); record(socket, seen); });
  servers.push(silent);
  await new Promise<void>(done => silent.listen(path, done));
  const cancel = new AbortController();
  setTimeout(() => cancel.abort(), 200);
  const started = Date.now();
  await expect(callNativeOwner(path, call, cancel.signal, undefined, undefined, () => {})).rejects.toMatchObject({ code: "plugin_timeout" });
  // No call was sent, so there is no final reply to drain for its logs.
  expect(Date.now() - started).toBeLessThan(700);
  expect(seen.map(line => JSON.parse(line).method)).toEqual(["_host.auth"]);
});

test("a call proven to the owner reaches it; an owner that restarted with a new key is told apart", async () => {
  useOwnerKey();
  const seen: string[] = [];
  const reply = (line: string) => {
    const frame = JSON.parse(line);
    return JSON.stringify({ jsonrpc: "2.0", id: frame.id, result: { value: { ok: true }, hello: null, logs: [] } });
  };
  const owner = await listen(authed(socket => record(socket, seen, reply)));
  expect(await callNativeOwner(owner.path, call)).toMatchObject({ value: { ok: true } });
  expect(JSON.parse(seen[0]!)).toMatchObject({ method: "_host.plugin.call", params: { id: "fx" } });
  expect(seen.join("\n")).not.toContain("_host.auth");

  // A restarted service proves its new key first; Core, holding the old one, rejects it and sends nothing more.
  const served: string[] = [];
  const restarted = await listen(authed(socket => record(socket, served, reply), randomBytes(32)));
  await expect(callNativeOwner(restarted.path, call)).rejects.toMatchObject({
    code: "plugin_unavailable",
    message: expect.stringContaining("failed authentication"),
    hint: expect.stringMatching(/restarted, reconnect.*not this connection's plugin owner/),
  });
  expect(served).toEqual([]);
});

test("a stand-in owner's key is the one Core holds, even after another test file replaced Core's", () => {
  const key = useOwnerKey();
  holdOwnerKey("a".repeat(64));
  expect(ownerKey()).toEqual(key);
  expect(heldOwnerKey()).toBe(key.toString("hex"));
  holdOwnerKey("not-a-key");
  ownerKey();
  expect(heldOwnerKey()).toBe(key.toString("hex"));
});
