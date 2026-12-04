import { OP_SCHEMAS } from "@pacer/protocol-schema/client/ops";
import { z } from "zod";
import { captureBroker } from "../desktop/capture-broker";
import { list as listClients } from "../clients/registry";
import { CoreError } from "../core/errors";
import type { OpDef } from "./ops";


const op = <P extends z.ZodTypeAny>(definition: OpDef<P>) => definition as unknown as OpDef;
export const desktopOps: Record<string, OpDef> = {
  "desktop.capture.register": op({ ...OP_SCHEMAS["desktop.capture.register"], handler: (ctx, params) => {
      if (!listClients(ctx).some(client => client.client_id === params.client_id && client.kind === "desktop")) throw new CoreError("not_found", "Desktop instance is not connected");
      return { worker_token: captureBroker(ctx.pacerHome).renew(params.client_id, params.worker_token) };
    } }),
  "desktop.capture.targets": op({ ...OP_SCHEMAS["desktop.capture.targets"], handler: ctx => captureBroker(ctx.pacerHome).targets() }),
  "desktop.capture.request": op({ ...OP_SCHEMAS["desktop.capture.request"], handler: (ctx, params) => {
      if (!listClients(ctx).some(client => client.client_id === params.client_id && client.kind === "desktop")) throw new CoreError("not_found", "Desktop instance is not connected");
      return captureBroker(ctx.pacerHome).request(params.client_id, params.window, params.mode, params.window_id);
    } }),
  "desktop.capture.claim": op({ ...OP_SCHEMAS["desktop.capture.claim"], handler: (ctx, params) => captureBroker(ctx.pacerHome).claim(params.client_id, params.worker_token, params.windows) }),
  "desktop.capture.complete": op({ ...OP_SCHEMAS["desktop.capture.complete"], handler: (ctx, params) => captureBroker(ctx.pacerHome).fail(params.request_id, params.worker_token, params.error) }),
  "desktop.capture.result": op({ ...OP_SCHEMAS["desktop.capture.result"], handler: (ctx, params) => captureBroker(ctx.pacerHome).result(params.request_id) }),
};
