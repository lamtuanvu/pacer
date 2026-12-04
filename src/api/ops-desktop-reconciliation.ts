import { OP_SCHEMAS } from "@pacer/protocol-schema/client/ops";
import { z } from "zod";
import { CoreError } from "../core/errors";
import { assessReconciliation } from "../update/desktop/reconciliation-assessment";
import type { OpDef } from "./ops";



const unavailable = () => { throw new CoreError("unavailable", "Service reconciliation is unavailable"); };

const op = <P extends z.ZodTypeAny>(definition: OpDef<P>) => definition as unknown as OpDef;
export const desktopReconciliationOps: Record<string, OpDef> = {
  "desktop.reconcile.status": op({ ...OP_SCHEMAS["desktop.reconcile.status"], handler: () => assessReconciliation(undefined) }),
  "desktop.reconcile.request": op({ ...OP_SCHEMAS["desktop.reconcile.request"], handler: unavailable }),
  "desktop.reconcile.cancel": op({ ...OP_SCHEMAS["desktop.reconcile.cancel"], handler: unavailable }),
};
