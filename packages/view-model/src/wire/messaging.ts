import type { MSG_KINDS, RELATIONS } from "@pacer/protocol-schema/client/params/messaging-types";

export type MsgKind = (typeof MSG_KINDS)[number];
export type MsgStatus = "held" | "pending" | "delivered" | "read";

export interface Message {
  id: string;
  taskId: string | null;
  rootId: string;
  from: string;
  to: string;
  kind: MsgKind;
  body: string;
  replyTo: string | null;
  requestId: string | null;
  status: MsgStatus;
  createdAt: number;
  deliveredAt: number | null;
  readAt: number | null;
  turnId: string | null;
}

export type Relation = (typeof RELATIONS)[number];