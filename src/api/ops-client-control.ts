import { OP_SCHEMAS } from "@pacer/protocol-schema/client/ops";
import { z } from 'zod';
import { clientControl } from '../clients/control';
import type { OpDef } from './ops';

const op = <P extends z.ZodTypeAny>(definition: OpDef<P>) => definition as unknown as OpDef;
export const clientControlOps: Record<string, OpDef> = {
  'client.control.enroll': op({ ...OP_SCHEMAS["client.control.enroll"], handler:(ctx,p)=>clientControl(ctx.pacerHome).enroll(p.kind,p.window,p.features) }),
  'client.control.targets': op({ ...OP_SCHEMAS["client.control.targets"], handler:ctx=>clientControl(ctx.pacerHome).targets() }),
  'client.control.request': op({ ...OP_SCHEMAS["client.control.request"], handler:(ctx,p)=>clientControl(ctx.pacerHome).request(p.client_id,p.action) }),
  'client.control.result': op({ ...OP_SCHEMAS["client.control.result"], handler:(ctx,p)=>clientControl(ctx.pacerHome).result(p.request_id) }),
  'client.control.claim': op({ ...OP_SCHEMAS["client.control.claim"], handler:(ctx,p)=>clientControl(ctx.pacerHome).claim(p.client_id,p.worker_token) }),
  'client.control.complete': op({ ...OP_SCHEMAS["client.control.complete"], handler:(ctx,p)=>clientControl(ctx.pacerHome).complete(p.request_id,p.worker_token,p.result,p.error) }),
};
