import { expect, test } from "bun:test";
import { CONNECTING_ERROR_CODE } from "../app/src/data/api";
import { connectingInvokeError, createIpcTransport } from "../app/src/platform/ipc";

test("connectingInvokeError recognizes JSON, plain, and prefixed shell errors", () => {
  expect(connectingInvokeError(new Error(JSON.stringify({ code: CONNECTING_ERROR_CODE })))).toBe(true);
  expect(connectingInvokeError(new Error("Service is connecting"))).toBe(true);
  expect(connectingInvokeError(new Error("ipc: Service is connecting"))).toBe(true);
  expect(connectingInvokeError(new Error("Service request failed"))).toBe(false);
});

test("createIpcTransport maps connecting invoke failures on request to a 503 connecting reply", async () => {
  for (const message of [
    JSON.stringify({ code: CONNECTING_ERROR_CODE, message: "Service is connecting" }),
    "Service is connecting",
    "service_call: Service is connecting",
  ]) {
    const transport = createIpcTransport({
      invoke: async () => {
        throw new Error(message);
      },
    });
    const response = await transport.request("/v3/ops/task.get", {
      method: "POST",
      body: "{}",
    });
    expect(response.status).toBe(503);
    const body = await response.json() as { error: { code: string; message: string } };
    expect(body.error.code).toBe(CONNECTING_ERROR_CODE);
    expect(body.error.message).toBe("Service is connecting");
  }
});

test("createIpcTransport rethrows unrelated invoke failures from request", async () => {
  const transport = createIpcTransport({
    invoke: async () => {
      throw new Error("Service request failed");
    },
  });
  await expect(transport.request("/v3/ops/task.get", { method: "POST", body: "{}" })).rejects.toThrow(
    "Service request failed",
  );
});
