// Operation schemas for src/api/ops-desktop-reconciliation (A1b). Verbatim from the registry; handlers stay in src.
import { schema, type OpSchema } from "./types";
import { z } from "zod";

export const identifier = z.string().regex(/^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$/);

export const request = z.object({ candidateId: identifier, expectRevision: z.number().int().min(0).max(Number.MAX_SAFE_INTEGER), requestId: identifier }).strict();

export const desktopReconciliationOps = {
  "desktop.reconcile.status": schema({ description: "Read bounded service reconciliation assessment; claims do not constitute native proof.", params: z.object({}).strict() }),
  "desktop.reconcile.request": schema({ description: "Request reconciliation of an inspected candidate; unavailable until native proof and implementation exist.", params: request }),
  "desktop.reconcile.cancel": schema({ description: "Cancel reconciliation; unavailable until reconciliation is implemented.", params: request }),
} as const satisfies Record<string, OpSchema>;
