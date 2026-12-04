

export const AGENTS = ["claude-code", "codex", "cursor", "grok", "agy", "opencode"] as const;

export type AgentId = (typeof AGENTS)[number];
