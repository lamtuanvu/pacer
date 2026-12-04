import { type AgentId } from "@pacer/protocol-schema/client/params/config-agent-id";
export { AGENTS, type AgentId } from "@pacer/protocol-schema/client/params/config-agent-id";
import type { AccountKind } from "./accounts";




export const ACCOUNT_KIND: Record<AgentId, AccountKind> = {
  "claude-code": "claude", codex: "codex", cursor: "cursor", grok: "grok", agy: "agy", opencode: "endpoint",
};
export function allowedPair(agent: AgentId, kind: AccountKind): boolean {
  return Object.hasOwn(ACCOUNT_KIND, agent) && ACCOUNT_KIND[agent] === kind;
}
