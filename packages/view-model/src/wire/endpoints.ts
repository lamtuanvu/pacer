export type CandidateGroup = "signed_in" | "local" | "catalog";

export type UsageClass = { usage: "quota" | "metered" | "unmetered"; quota_source?: "arkcli"; known: boolean };

export interface Candidate {
  group: CandidateGroup;
  provider: string;
  name: string;
  added: string | null;
  usage: UsageClass;
  base_url?: string;
  models?: number;
  model?: string | null;
}

export interface Detection {
  candidates: Candidate[];
  opencode: boolean;
  catalog: "fresh" | "stale" | "offline";
  notes: string[];
}

export interface ModelChoice {
  id: string;
  name?: string;
  context: number;
  output: number;
  tools: boolean;
  costIn: number | null;
  costOut: number | null;
}