import { z } from "zod";
import { CoreError } from "../core/errors";
import { currentVersion } from "../update/version";
import { appManagedStatus } from "../update/desktop-status";
import type { OpDef } from "./ops";
const identifier = z.string().regex(/^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$/);
const request = { installationId: identifier, requestId: identifier, expectRevision: z.number().int().min(0).max(Number.MAX_SAFE_INTEGER) };
/**
 * Kept registered for older clients until the next protocol major (API-2). The desktop app
 * manages its own updates (ADR 0034) and adoption is retired (ADR 0036): this service runs no
 * update runtime, so every initiating operation refuses and status is always idle.
 */
const appManages = (): never => { throw new CoreError("not_allowed", "The desktop app manages its own updates", "Open pacer and use Settings > Updates."); };
const adoptionRetired = (): never => { throw new CoreError("not_allowed", "Service adoption is retired", "Open pacer and choose Use the app's service in Settings > Updates."); };
const retired = "Retired: the desktop app manages its own updates. Always fails with not_allowed; removed in the next protocol major.";
const retiredAdoption = "Retired: service adoption is replaced by Use the app's service in the desktop app. Always fails with not_allowed; removed in the next protocol major.";
const op = <P extends z.ZodTypeAny>(definition: OpDef<P>) => definition as unknown as OpDef;
export const desktopUpdateOps: Record<string, OpDef> = {
  "desktop.update.status": op({ description: "Retired: the desktop app manages its own updates. Always returns an idle status with no actions for the requested installation; its error (app_managed) says where updates are now and how to get the latest app. Removed in the next protocol major.", params: z.object({ installationId: identifier }).strict(), handler: (_ctx, p) => appManagedStatus(p.installationId, currentVersion()) }),
  "desktop.update.check": op({ description: retired, params: z.object(request).strict(), handler: appManages }),
  "desktop.update.download": op({ description: retired, params: z.object(request).strict(), handler: appManages }),
  "desktop.update.restart": op({ description: retired, params: z.object({ ...request, version: z.string().regex(/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/) }).strict(), handler: appManages }),
  "desktop.update.cancel": op({ description: retired, params: z.object(request).strict(), handler: appManages }),
  "desktop.update.adopt": op({ description: retiredAdoption, params: z.object(request).strict(), handler: adoptionRetired }),
  "desktop.update.adoptCancel": op({ description: retiredAdoption, params: z.object(request).strict(), handler: adoptionRetired }),
  "desktop.update.configure": op({ description: retired, params: z.object({ ...request, autoDownload: z.boolean() }).strict(), handler: appManages }),
};
