import { ACTIVITY_KINDS } from "@pacer/protocol-schema/client/params/activity-types";
type ActivityKind = typeof ACTIVITY_KINDS[number];
export interface ActivityEntry {
  id: string;
  at: number;
  kind: ActivityKind;
  level: "info" | "warn" | "error";
  text: string;
  /** RepoRef.key. */
  repo?: string;
  taskId?: string;
  executor?: string;
  host?: string;
  /** The machine id, once this pacer home has an identity. */
  machineId?: string;
  /** Where the entry originated, when not a normal interactive verdict. */
  source?: "resumed-caller";
}
