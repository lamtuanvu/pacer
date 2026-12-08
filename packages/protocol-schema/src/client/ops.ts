// One record per daemon operation; the daemon registry spreads these.
import { z } from "zod";
import { agentSessionsOps } from "./op-schemas/agent-sessions";
import { assistantOps } from "./op-schemas/assistant";
import { canvasOps } from "./op-schemas/canvas";
import { clientControlOps } from "./op-schemas/client-control";
import { coreOps } from "./op-schemas/core";
import { desktopOps } from "./op-schemas/desktop";
import { desktopReconciliationOps } from "./op-schemas/desktop-reconciliation";
import { desktopUpdateOps } from "./op-schemas/desktop-update";
import { discoveryOps } from "./op-schemas/discovery";
import { msgOps } from "./op-schemas/msg";
import { pluginToolOps } from "./op-schemas/plugin-tools";
import { sessionOps } from "./op-schemas/session";
import { terminalOps } from "./op-schemas/terminal";
import { workflowOps } from "./op-schemas/workflow";

export type { OpSchema } from "./op-schemas/types";

export const OP_SCHEMAS = {
  ...agentSessionsOps,
  ...assistantOps,
  ...canvasOps,
  ...clientControlOps,
  ...coreOps,
  ...desktopOps,
  ...desktopReconciliationOps,
  ...desktopUpdateOps,
  ...discoveryOps,
  ...msgOps,
  ...pluginToolOps,
  ...sessionOps,
  ...terminalOps,
  ...workflowOps,
} as const;

export type OpName = keyof typeof OP_SCHEMAS;

/** Sorted operation names with their JSON Schema params (`z.toJSONSchema`). */
export function opJsonSchemas(): Record<string, { description: string; params: unknown }> {
  return Object.fromEntries(Object.keys(OP_SCHEMAS).sort().map(name => {
    const def = OP_SCHEMAS[name as OpName];
    return [name, { description: def.description, params: JSON.parse(JSON.stringify(z.toJSONSchema(def.params))) }];
  }));
}
