import { OP_SCHEMAS } from "@pacer/protocol-schema/client/ops";
import { z } from "zod";
import type { OpDef } from "./ops";
import { CoreError } from "../core/errors";

const op = <P extends z.ZodTypeAny>(def: OpDef<P>) => def as unknown as OpDef;
const unavailable = () => {
  throw new CoreError("unavailable", "terminal operations run in the pacer front door");
};

export const terminalOps: Record<string, OpDef> = {
  "terminal.list": op({ ...OP_SCHEMAS["terminal.list"], handler: () => unavailable() }),
  "terminal.create": op({ ...OP_SCHEMAS["terminal.create"], handler: () => unavailable() }),
  "terminal.rename": op({ ...OP_SCHEMAS["terminal.rename"], handler: () => unavailable() }),
  "terminal.close": op({ ...OP_SCHEMAS["terminal.close"], handler: () => unavailable() }),
};
