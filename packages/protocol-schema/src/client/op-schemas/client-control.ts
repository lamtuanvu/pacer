import { schema, type OpSchema } from "./types";
import { clientAction } from "../params/clients-control";
import { z } from "zod";

const id = z.string().regex(/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/), token = z.string().regex(/^[0-9a-f]{64}$/);

const worker = {client_id: id, worker_token: token};

export const clientControlOps = {
  "client.control.enroll": schema({ description: 'Enroll a connected app-page control worker; ephemeral credential is used only by that page. Does not grant native update authority.', params: z.object({kind:z.enum(['app','desktop']),window:z.enum(['main','tray']),features:z.array(z.string().max(64)).max(16).optional().describe('What the worker is for: canvas.report:<project id> renders boards of the canvas project the page shows and uploads their layout; such a worker is no target for other actions. Unknown ones are ignored.')}) }),
  "client.control.targets": schema({ description: 'List connected page targets for appearance, navigation and native window controls. Select an explicit client_id.', params: z.object({}) }),
  "client.control.request": schema({ description: 'Request an allowlisted action on an explicit connected client; navigation requires a main target to preserve its form guard. Poll client.control.result; pending is not success. Native quit may disconnect before acknowledgment, leaving an unknown outcome.', params: z.object({client_id:id,action:clientAction}) }),
  "client.control.result": schema({ description: 'Read client action status and acknowledgment; timeout is failed, never successful.', params: z.object({request_id:id}) }),
  "client.control.claim": schema({ description: 'Page worker polls for an action; renews its lease (60 seconds, 150 for a canvas page). Worker credential must remain private.', params: z.object(worker) }),
  "client.control.complete": schema({ description: 'Page worker acknowledges an applied action or a bounded failure code.', params: z.object({request_id:id,worker_token:token,result:z.json().optional(),error:z.enum(['unsupported','client_failed','navigation_cancelled']).optional()}) }),
} as const satisfies Record<string, OpSchema>;
