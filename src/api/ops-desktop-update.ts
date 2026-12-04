import { OP_SCHEMAS } from "@pacer/protocol-schema/client/ops";
import { z } from "zod";
import { desktopUpdateRuntime } from "../update/desktop/service";
import type { OpDef, OpDeps } from "./ops";
import type { Ctx } from "../types";


const runtime = (ctx: Ctx, deps: OpDeps) => deps.desktopUpdates ?? desktopUpdateRuntime(ctx);
const op = <P extends z.ZodTypeAny>(definition: OpDef<P>) => definition as unknown as OpDef;
export const desktopUpdateOps: Record<string, OpDef> = {
  "desktop.update.status": op({ ...OP_SCHEMAS["desktop.update.status"], handler: (ctx, p, deps) => runtime(ctx, deps).status(p.installationId) }),
  "desktop.update.check": op({ ...OP_SCHEMAS["desktop.update.check"], handler: (ctx, p, deps) => runtime(ctx, deps).check(p) }),
  "desktop.update.download": op({ ...OP_SCHEMAS["desktop.update.download"], handler: (ctx, p, deps) => runtime(ctx, deps).download(p) }),
  "desktop.update.restart": op({ ...OP_SCHEMAS["desktop.update.restart"], handler: (ctx, p, deps) => {
    const service = runtime(ctx, deps);
    return service.restart({ ...p, clientId: service.boundClientId(p.installationId) });
  } }),
  "desktop.update.cancel": op({ ...OP_SCHEMAS["desktop.update.cancel"], handler: (ctx, p, deps) => runtime(ctx, deps).cancel(p) }),
  "desktop.update.adopt": op({ ...OP_SCHEMAS["desktop.update.adopt"], handler:(ctx,p,deps)=>runtime(ctx,deps).adopt(p) }),
  "desktop.update.adoptCancel": op({ ...OP_SCHEMAS["desktop.update.adoptCancel"], handler:(ctx,p,deps)=>runtime(ctx,deps).adoptCancel(p) }),
  "desktop.update.configure": op({ ...OP_SCHEMAS["desktop.update.configure"], handler: (ctx, p, deps) => runtime(ctx, deps).configure(p) }),
};
