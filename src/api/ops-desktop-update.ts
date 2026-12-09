import { z } from "zod";
import { appManagesUpdates, desktopUpdateRuntime } from "../update/desktop/service";
import type { OpDef, OpDeps } from "./ops";
import type { Ctx } from "../types";
const identifier = z.string().regex(/^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$/);
const request = { installationId: identifier, requestId: identifier, expectRevision: z.number().int().min(0).max(Number.MAX_SAFE_INTEGER) };
const runtime = (ctx: Ctx, deps: OpDeps) => deps.desktopUpdates ?? desktopUpdateRuntime(ctx);
/**
 * Kept for older clients (API-2); the desktop app manages its own updates (ADR 0034). The runtime
 * refuses with the Settings hint, or, for an app older than this service, with how to get the
 * latest app. Without a running update service the Settings hint applies.
 */
const refused = (ctx: Ctx, p: { installationId: string }, deps: OpDeps): never => {
  let updates;
  try { updates = runtime(ctx, deps); } catch { throw appManagesUpdates(); }
  throw updates.refusal(p.installationId);
};
const op = <P extends z.ZodTypeAny>(definition: OpDef<P>) => definition as unknown as OpDef;
export const desktopUpdateOps: Record<string, OpDef> = {
  "desktop.update.status": op({ description: "Read a registered desktop installation's update status. The desktop app manages its own updates: the phase is idle with no update actions unless an older version's updater is still finishing its install. An app older than this service sees phase error with no actions, and the error's hint says where to get the latest app.", params: z.object({ installationId: identifier }).strict(), handler: (ctx, p, deps) => runtime(ctx, deps).status(p.installationId) }),
  "desktop.update.check": op({ description: "Retired: the desktop app manages its own updates. Always fails with not_allowed, whose hint says how to get the latest app when the installation's app is older than this service; removed in the next protocol major.", params: z.object(request).strict(), handler: refused }),
  "desktop.update.download": op({ description: "Retired: the desktop app manages its own updates. Always fails with not_allowed, whose hint says how to get the latest app when the installation's app is older than this service; removed in the next protocol major.", params: z.object(request).strict(), handler: refused }),
  "desktop.update.restart": op({ description: "Retired: the desktop app manages its own updates. Always fails with not_allowed, whose hint says how to get the latest app when the installation's app is older than this service; removed in the next protocol major.", params: z.object({ ...request, version: z.string().regex(/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/) }).strict(), handler: refused }),
  "desktop.update.cancel": op({ description: "Retired: the desktop app manages its own updates. Always fails with not_allowed, whose hint says how to get the latest app when the installation's app is older than this service; removed in the next protocol major.", params: z.object(request).strict(), handler: refused }),
  "desktop.update.adopt": op({description:"Explicitly transfer the inspected attached service registration to this desktop bundled CLI when idle.",params:z.object(request).strict(),handler:(ctx,p,deps)=>runtime(ctx,deps).adopt(p)}),
  "desktop.update.adoptCancel": op({description:"Cancel a waiting service adoption using its adoption revision before reservation.",params:z.object(request).strict(),handler:(ctx,p,deps)=>runtime(ctx,deps).adoptCancel(p)}),
  "desktop.update.configure": op({ description: "Retired: the desktop app manages its own updates. Always fails with not_allowed, whose hint says how to get the latest app when the installation's app is older than this service; removed in the next protocol major.", params: z.object({ ...request, autoDownload: z.boolean() }).strict(), handler: refused }),
};
