// Operation schemas for src/api/ops-desktop-update (A1b). Verbatim from the registry; handlers stay in src.
import { schema, type OpSchema } from "./types";
import { z } from "zod";

export const identifier = z.string().regex(/^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$/);

export const request = { installationId: identifier, requestId: identifier, expectRevision: z.number().int().min(0).max(Number.MAX_SAFE_INTEGER) };

export const desktopUpdateOps = {
  "desktop.update.status": schema({ description: "Read a registered desktop installation's public update status.", params: z.object({ installationId: identifier }).strict() }),
  "desktop.update.check": schema({ description: "Check the verified desktop release feed, bypassing the cached check; update-check opt-outs still apply.", params: z.object(request).strict() }),
  "desktop.update.download": schema({ description: "Download and verify the offered complete desktop release.", params: z.object(request).strict() }),
  "desktop.update.restart": schema({ description: "Request restart into the displayed desktop version/revision when idle; permission expires with the verified desktop session.", params: z.object({ ...request, version: z.string().regex(/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/) }).strict() }),
  "desktop.update.cancel": schema({ description: "Cancel a desktop check, download or waiting restart before reservation.", params: z.object(request).strict() }),
  "desktop.update.adopt": schema({ description: "Explicitly transfer the inspected attached service registration to this desktop bundled CLI when idle.", params: z.object(request).strict() }),
  "desktop.update.adoptCancel": schema({ description: "Cancel a waiting service adoption using its adoption revision before reservation.", params: z.object(request).strict() }),
  "desktop.update.configure": schema({ description: "Set automatic desktop downloads without granting restart permission.", params: z.object({ ...request, autoDownload: z.boolean() }).strict() }),
} as const satisfies Record<string, OpSchema>;
