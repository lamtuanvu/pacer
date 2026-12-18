import { schema, type OpSchema } from "./types";
import { z } from "zod";

const identifier = z.string().regex(/^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$/);

const request = { installationId: identifier, requestId: identifier, expectRevision: z.number().int().min(0).max(Number.MAX_SAFE_INTEGER) };

export const desktopUpdateOps = {
  "desktop.update.status": schema({ description: "Retired: the desktop app manages its own updates. Always returns an idle status with no actions for the requested installation; its error (app_managed) says where updates are now and how to get the latest app. Removed in the next protocol major.", params: z.object({ installationId: identifier }).strict() }),
  "desktop.update.check": schema({ description: "Retired: the desktop app manages its own updates. Always fails with not_allowed; removed in the next protocol major.", params: z.object(request).strict() }),
  "desktop.update.download": schema({ description: "Retired: the desktop app manages its own updates. Always fails with not_allowed; removed in the next protocol major.", params: z.object(request).strict() }),
  "desktop.update.restart": schema({ description: "Retired: the desktop app manages its own updates. Always fails with not_allowed; removed in the next protocol major.", params: z.object({ ...request, version: z.string().regex(/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/) }).strict() }),
  "desktop.update.cancel": schema({ description: "Retired: the desktop app manages its own updates. Always fails with not_allowed; removed in the next protocol major.", params: z.object(request).strict() }),
  "desktop.update.adopt": schema({ description: "Retired: service adoption is replaced by Use the app's service in the desktop app. Always fails with not_allowed; removed in the next protocol major.", params: z.object(request).strict() }),
  "desktop.update.adoptCancel": schema({ description: "Retired: service adoption is replaced by Use the app's service in the desktop app. Always fails with not_allowed; removed in the next protocol major.", params: z.object(request).strict() }),
  "desktop.update.configure": schema({ description: "Retired: the desktop app manages its own updates. Always fails with not_allowed; removed in the next protocol major.", params: z.object({ ...request, autoDownload: z.boolean() }).strict() }),
} as const satisfies Record<string, OpSchema>;
