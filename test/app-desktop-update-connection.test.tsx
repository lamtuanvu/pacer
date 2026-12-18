import { expect, test } from "bun:test";
import { renderToString } from "preact-render-to-string";
import { openDesktopTakeover, readDesktopUpdateConnection, retryServiceMove } from "../app/src/data/desktop";
import { DesktopUpdateConnection, ServiceMoveNotice, reviewServiceReplacement } from "../app/src/screens/settings/DesktopUpdateConnection";
import { desktopConnectionView } from "../src/view-model/updates";

test("native update connection is read independently of the service snapshot", async () => {
  const calls: [string, unknown][] = [];
  const status = await readDesktopUpdateConnection({ __TAURI__: { core: { invoke: async (command, args) => { calls.push([command, args]); return { state: "unavailable", reason: "service-identity" }; } } } });
  expect(calls).toEqual([["desktop_update_connection", { supports: ["service-takeover"] }]]);
  expect(status).toEqual({ state: "unavailable", reason: "service-identity" });
  expect(await readDesktopUpdateConnection({})).toBeNull();
});

test("supported takeover reason offers only the bundled shell page", async () => {
  const calls: string[] = [];
  const host = { __TAURI__: { core: { invoke: async (command: string) => { calls.push(command); return command === "desktop_update_connection" ? { state: "unavailable", reason: "service-takeover" } : undefined; } } } };
  const connection = await readDesktopUpdateConnection(host);
  expect(connection?.reason).toBe("service-takeover");
  const html = renderToString(<DesktopUpdateConnection connection={connection}/>);
  expect(html).toContain("The pacer service runs another copy of pacer, not this app's.");
  expect(html).toContain(">Use the app's service</button>");
  // The control sits outside the live status region, so it is not announced as status.
  const status = html.slice(html.indexOf('role="status"'), html.indexOf("</div>", html.indexOf('role="status"')));
  expect(status).not.toContain("<button");
  expect(html.indexOf("<button")).toBeGreaterThan(html.indexOf("</div>", html.indexOf('role="status"')));
  await openDesktopTakeover(host);
  expect(calls).toEqual(["desktop_update_connection", "takeover_open"]);
});

test("a takeover page that cannot be opened is reported in plain copy", async () => {
  const view = desktopConnectionView({ state: "unavailable", reason: "service-takeover" });
  expect(view.takeoverAction).toBe("Use the app's service");
  expect(await reviewServiceReplacement(async () => {}, view.takeoverError)).toBeNull();
  const error = await reviewServiceReplacement(async () => { throw new Error("No service takeover was detected"); }, view.takeoverError);
  expect(error?.message).toBe("The page for using the app's service couldn't be opened. The service may have changed; check again in a moment.");
  // Older shells without the command fail the same visible way.
  expect((await reviewServiceReplacement(() => openDesktopTakeover({}), view.takeoverError))?.message).toBe(view.takeoverError);
  for (const reason of ["service-identity", "connection", "handshake", null]) {
    expect(desktopConnectionView({ state: "unavailable", reason }).takeoverAction).toBeNull();
  }
  expect(desktopConnectionView({ state: "unavailable", reason: "handshake" }).detail).toContain("during handshake");
});

test("connection diagnostics reject malformed or unknown native payloads", async () => {
  for (const value of [null, {}, { state: "available", reason: "secret" }, { state: "unknown", reason: null }]) {
    await expect(readDesktopUpdateConnection({ __TAURI__: { core: { invoke: async () => value } } })).rejects.toThrow("update connection");
  }
});

test("failed OTA identity is explicit and does not masquerade as a manual-update requirement", () => {
  const html = renderToString(<DesktopUpdateConnection connection={{ state: "unavailable", reason: "service-identity" }}/>);
  expect(html).toContain("Automatic desktop updates are unavailable");
  expect(html).toContain("connected service");
  expect(html).not.toContain("Download desktop app");
  expect(html).not.toContain("Restart to update");
  expect(html).toContain('role="status"');
});

test("settings identifies a different terminal build after a successful service connection", () => {
  const html = renderToString(<DesktopUpdateConnection connection={{ state: "available", reason: null, terminalCommandDifferent: true }}/>);
  expect(html).toContain("The terminal command and the service run different builds.");
});

test("native pending, available and unsupported states preserve explicit null reasons", async () => {
  for (const state of ["connecting", "available", "unsupported"] as const) {
    const value = { state, reason: null };
    expect(await readDesktopUpdateConnection({ __TAURI__: { core: { invoke: async () => value } } })).toEqual(value);
  }
});

test("older native shells report unknown-command failures instead of inventing update readiness", async () => {
  await expect(readDesktopUpdateConnection({ __TAURI__: { core: { invoke: async () => { throw new Error("unknown command"); } } } })).rejects.toThrow("unknown command");
});

test("handshake and future reasons or error kinds degrade without losing the view", async () => {
  const read = (value: unknown) => readDesktopUpdateConnection({ __TAURI__: { core: { invoke: async () => value } } });
  const handshake = await read({ state: "unavailable", reason: "handshake" });
  expect(handshake).toEqual({ state: "unavailable", reason: "handshake" });
  expect(renderToString(<DesktopUpdateConnection connection={handshake}/>)).toContain("during handshake");
  const future = await read({ state: "unavailable", reason: "from-the-future" });
  expect(future).toEqual({ state: "unavailable", reason: "connection" });
  const unknownError = await read({ state: "unavailable", reason: "connection", error: "new-kind" });
  expect(unknownError).toEqual({ state: "unavailable", reason: "connection" });
  expect(renderToString(<DesktopUpdateConnection connection={unknownError}/>)).toContain("verified desktop update connection");
  expect(await read({ state: "unavailable", reason: "connection", error: "busy" })).toEqual({ state: "unavailable", reason: "connection", error: "busy" });
  expect(await read({ state: "unavailable", reason: "from-the-future", error: "busy" })).toEqual({ state: "unavailable", reason: "connection" });
  expect(await read({ state: "unavailable", reason: "handshake", error: "busy" })).toEqual({ state: "unavailable", reason: "handshake" });
  for (const reason of [5, {}, true]) await expect(read({ state: "unavailable", reason })).rejects.toThrow("update connection");
  await expect(read({ state: "bogus", reason: "handshake" })).rejects.toThrow("update connection");
});

test("a failed move of the service shows plain words, the raw error as a detail and Try again, without blocking", async () => {
  const calls: string[] = [];
  const move = { title: "pacer couldn't move the service to this app's copy", reason: "The service couldn't be registered with this app's copy. pacer tries again automatically.", detail: "pacer service install failed (exit status: 1)", reinstall: false };
  const host = { __TAURI__: { core: { invoke: async (command: string) => {
    calls.push(command);
    return command === "desktop_update_connection" ? { state: "unsupported", reason: null, serviceMove: move } : undefined;
  } } } };
  const connection = await readDesktopUpdateConnection(host);
  expect(connection?.serviceMove).toEqual(move);
  const html = renderToString(<ServiceMoveNotice connection={connection} retry={() => retryServiceMove(host)}/>);
  // Plain words in the status region; the command and exit status only inside the closed disclosure.
  const status = html.slice(html.indexOf('role="status"'), html.indexOf("</div>", html.indexOf('role="status"')));
  expect(status).toContain("pacer couldn't move the service to this app's copy");
  expect(status).toContain("pacer tries again automatically.");
  expect(status).not.toContain("exit status");
  expect(html).toContain("<details");
  expect(html).not.toContain("<details open");
  expect(html).toContain("<summary>Technical details</summary>");
  expect(html).toContain('<code class="pc-code-wrap">pacer service install failed (exit status: 1)</code>');
  expect(html).toContain("pacer service install failed (exit status: 1)");
  // No countdown that would re-announce on every poll.
  expect(html).not.toMatch(/in \d+ (s|min)/);
  expect(html).toContain(">Try again</button>");
  await retryServiceMove(host);
  expect(calls).toEqual(["desktop_update_connection", "service_move_retry"]);
  // Only a reinstall helps: no Try again.
  const reinstall = renderToString(<ServiceMoveNotice connection={{ state: "unsupported", reason: null, serviceMove: { ...move, reason: "This copy of pacer is missing its command-line tool. Reinstall pacer to fix it.", reinstall: true } }}/>);
  expect(reinstall).toContain("Reinstall pacer");
  expect(reinstall).not.toContain("Try again");
  // Nothing failed, or a malformed field from another desktop: no notice.
  expect(renderToString(<ServiceMoveNotice connection={{ state: "unsupported", reason: null }}/>)).toBe("");
  const odd = await readDesktopUpdateConnection({ __TAURI__: { core: { invoke: async () => ({ state: "unsupported", reason: null, serviceMove: { error: 1 } }) } } });
  expect(odd?.serviceMove).toBeUndefined();
  await expect(retryServiceMove({})).rejects.toThrow("Service move unavailable");
});
