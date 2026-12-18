import { OP_SCHEMAS } from "@pacer/protocol-schema/client/ops";
import { z } from "zod";
import { CoreError } from "../core/errors";
import { currentVersion } from "../update/version";
import { appManagedStatus } from "../update/desktop-status";
import type { OpDef } from "./ops";
/**
 * Kept registered for older clients until the next protocol major (API-2). The desktop app
 * manages its own updates (ADR 0034) and adoption is retired (ADR 0036): this service runs no
 * update runtime, so every initiating operation refuses and status is always idle.
 */
const appManages = (): never => { throw new CoreError("not_allowed", "The desktop app manages its own updates", "Open pacer and use Settings > Updates."); };
const adoptionRetired = (): never => { throw new CoreError("not_allowed", "Service adoption is retired", "Open pacer and choose Use the app's service in Settings > Updates."); };
const op = <P extends z.ZodTypeAny>(definition: OpDef<P>) => definition as unknown as OpDef;
export const desktopUpdateOps: Record<string, OpDef> = {
  "desktop.update.status": op({ ...OP_SCHEMAS["desktop.update.status"], handler: (_ctx, p) => appManagedStatus(p.installationId, currentVersion()) }),
  "desktop.update.check": op({ ...OP_SCHEMAS["desktop.update.check"], handler: appManages }),
  "desktop.update.download": op({ ...OP_SCHEMAS["desktop.update.download"], handler: appManages }),
  "desktop.update.restart": op({ ...OP_SCHEMAS["desktop.update.restart"], handler: appManages }),
  "desktop.update.cancel": op({ ...OP_SCHEMAS["desktop.update.cancel"], handler: appManages }),
  "desktop.update.adopt": op({ ...OP_SCHEMAS["desktop.update.adopt"], handler: adoptionRetired }),
  "desktop.update.adoptCancel": op({ ...OP_SCHEMAS["desktop.update.adoptCancel"], handler: adoptionRetired }),
  "desktop.update.configure": op({ ...OP_SCHEMAS["desktop.update.configure"], handler: appManages }),
};
