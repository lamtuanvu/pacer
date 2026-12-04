// Moved verbatim from src/config/runner-id.ts (A1b). The src module re-exports these names.
import { AGENTS, AgentId } from "./config-agent-id";

export interface RunnerId { agent: AgentId; account: string | null; host: string | null }

export function parseRunnerId(id: string): RunnerId | null {
  const m = /^([a-z0-9][a-z0-9-]*)(?:#([a-z0-9][a-z0-9-]*))?(?:@([a-z0-9][a-z0-9-]*))?$/.exec(id);
  if (!m || !(AGENTS as readonly string[]).includes(m[1])) return null;
  return { agent: m[1] as AgentId, account: m[2] ?? null, host: m[3] === "local" ? null : m[3] ?? null };
}
