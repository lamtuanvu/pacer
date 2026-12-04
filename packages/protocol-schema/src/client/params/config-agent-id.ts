// Moved verbatim from src/config/agent-id.ts (A1b). The src module re-exports these names.


export const AGENTS = ["claude-code", "codex", "cursor", "grok", "agy", "opencode"] as const;

export type AgentId = (typeof AGENTS)[number];
