export type AgentId = "claude-code" | "codex" | "cursor" | "opencode";

export interface AgentDetection {
  agent: AgentId;
  found: boolean;
  version: string | null;
  path: string | null;
  install_hint: string;
}