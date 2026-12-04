// Operation schemas for src/api/ops-desktop (A1b). Verbatim from the registry; handlers stay in src.
import { schema, type OpSchema } from "./types";
import { z } from "zod";

export const id = z.string().min(1).max(128);

export const credential = z.string().regex(/^[0-9a-f]{64}$/);

export const desktopOps = {
  "desktop.capture.register": schema({ description: "Renew a capture worker credential for an existing connected desktop instance after expiry or recovery.", params: z.object({ client_id: id, worker_token: credential }) }),
  "desktop.capture.targets": schema({ description: "List owned windows reported by connected authenticated desktop capture workers.", params: z.object({}) }),
  "desktop.capture.request": schema({ description: "Request a capture of an owned desktop main or tray window; poll desktop.capture.result.", params: z.object({ client_id: id, window: z.enum(["main", "tray"]), mode: z.enum(["window", "content"]).default("window"), window_id: z.string().regex(/^[0-9]{1,20}$/).optional() }) }),
  "desktop.capture.claim": schema({ description: "Claim the next capture for the authenticated desktop worker; worker credential comes from client.register capture=true.", params: z.object({ client_id: id, worker_token: credential, windows: z.array(z.object({label: z.enum(["main", "tray"]), window_id: z.string().regex(/^[0-9]+$/), pid: z.number().int().min(2)})).max(2).optional() }) }),
  "desktop.capture.complete": schema({ description: "Report a failed capture. Successful PNG bytes use the bounded authenticated image upload route.", params: z.object({ request_id: id, worker_token: credential, error: z.enum(["permission_denied", "window_unavailable", "unsupported_platform", "capture_failed", "capture_timeout"]) }) }),
  "desktop.capture.result": schema({ description: "Read capture status/metadata; completed PNG is at /v3/desktop/capture/<request_id>/image with normal authentication.", params: z.object({ request_id: id }) }),
} as const satisfies Record<string, OpSchema>;
