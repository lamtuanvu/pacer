export interface AvailableModel {
  id: string;
  name?: string;
  context?: number;
  output?: number;
  tools?: boolean;
  costIn?: number | null;
  costOut?: number | null;
  release?: string;
}

export type ModelSource = "opencode" | "connection" | "codex" | "cursor" | "grok" | "agy" | "discovery" | "none";

export interface AvailableModels {
  runner: string;
  source: ModelSource;
  models: AvailableModel[] | null;
  fetchedAt: number;
  note?: string;
  provider?: string;
}