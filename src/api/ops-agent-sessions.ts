import { OP_SCHEMAS } from "@pacer/protocol-schema/client/ops";
import { z } from 'zod';
import type { OpDef } from './ops';
import { createAgentSession, listAgentSessions, getAgentSession, changeAgentSession } from '../session/agents';

const op=<P extends z.ZodTypeAny>(def:OpDef<P>)=>def as unknown as OpDef;

export const agentSessionOps:Record<string,OpDef>={
 'session.agent.list':op({ ...OP_SCHEMAS["session.agent.list"], handler:(ctx,p)=>listAgentSessions(ctx,p.task_id) }),
 'session.agent.get':op({ ...OP_SCHEMAS["session.agent.get"], handler:(ctx,p)=>getAgentSession(ctx,p.task_id,p.id) }),
 'session.agent.create':op({ ...OP_SCHEMAS["session.agent.create"], handler:(ctx,p)=>createAgentSession(ctx,p) }),
 'session.agent.end':op({ ...OP_SCHEMAS["session.agent.end"], handler:(ctx,p)=>changeAgentSession(ctx,p,'end') }),
 'session.agent.retry':op({ ...OP_SCHEMAS["session.agent.retry"], handler:(ctx,p)=>changeAgentSession(ctx,p,'retry') }),
 'session.agent.resume':op({ ...OP_SCHEMAS["session.agent.resume"], handler:(ctx,p)=>changeAgentSession(ctx,p,'resume') }),
};
