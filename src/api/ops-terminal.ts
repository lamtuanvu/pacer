import { OP_SCHEMAS } from "@pacer/protocol-schema/client/ops";
import { z } from "zod";
import type { OpDef } from "./ops";
import { CoreError } from "../core/errors";
import { isExecutorSession } from "../install/role";
import { closeTerminal, createTerminal, listTerminals, renameTerminal } from "../terminal/workspace";
import type { Ctx } from "../types";



const op = <P extends z.ZodTypeAny>(def: OpDef<P>) => def as unknown as OpDef;
function requireHuman(ctx: Ctx): void {
  if (isExecutorSession(ctx)) throw new CoreError("not_allowed", "Executor sessions cannot manage general terminals");
}

export const terminalOps: Record<string, OpDef> = {
  "terminal.list": op({ ...OP_SCHEMAS["terminal.list"], handler: ctx => { requireHuman(ctx); return listTerminals(ctx); } }),
  "terminal.create": op({ ...OP_SCHEMAS["terminal.create"], handler: (ctx, p) => {
      requireHuman(ctx);
      return createTerminal(ctx, { requestId: p.request_id, kind: "shell", cwd: p.cwd });
    } }),
  "terminal.rename": op({ ...OP_SCHEMAS["terminal.rename"], handler: (ctx, p) => { requireHuman(ctx); return renameTerminal(ctx, p.id, p.title, p.expect_rev); } }),
  "terminal.close": op({ ...OP_SCHEMAS["terminal.close"], handler: (ctx, p) => { requireHuman(ctx); return closeTerminal(ctx, p.id, p.expect_rev); } }),
};
