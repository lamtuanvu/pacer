import type {
  EligibilityDecision,
  EvidenceScope,
  ReconciledEvidence,
} from "@pacer/protocol-schema/shared/evidence-types";
import type {
  UsageKind,
  UsageSource,
  UsageState,
  UsageWindowState,
  Verdict,
} from "@pacer/protocol-schema/shared/usage-types";
import type { TierTargets } from "@pacer/protocol-schema/dispatch/types";
import type { PolicySummary } from "../words";
import type { PauseState } from "./pause";

export type Mode = "strict" | "normal" | "relaxed" | "emergency";

export interface ModeHold {
  mode: Mode;
  until: number;
}

export interface ProviderStatus {
  eligibility?: EligibilityDecision;
  evidenceScope?: EvidenceScope;
  evidenceRevision?: number;
  id: string;
  agent?: string;
  account?: string;
  usage: UsageKind;
  windows: UsageWindowState[];
  binding: UsageWindowState | null;
  verdict: Verdict;
  installed: boolean;
  unavailableReason?: string;
  signedOutReason?: string;
  cliSignedIn?: boolean | null;
  endpointNotTested?: true;
  stale: boolean;
  error?: string;
  errorCode?: string;
  brokenReason?: string;
  blockedReason?: string;
  blockedUntil?: number | null;
  usageState?: UsageState;
}

export interface TierFallback {
  targetTier: TierTargets["complex"];
  reason: string;
}

export interface RankedExecutor {
  eligibility?: EligibilityDecision;
  fallback?: "uncertain";
  id: string;
  account?: string;
  score: number;
  verdict: Verdict;
  reason: string;
  tierFallback?: TierFallback;
}

export interface Excluded {
  eligibility?: EligibilityDecision;
  id: string;
  account?: string;
  reason: string;
}

export interface AccountStatus {
  eligibility?: EligibilityDecision;
  evidence?: ReconciledEvidence;
  name: string;
  kind: string;
  verdict: Verdict;
  usedPct: number | null;
  pacePct: number | null;
  resetsAt: number | null;
  window: string | null;
  stale: boolean;
  source: UsageSource | null;
  remoteHost?: string;
  capturedAt: number | null;
  runners: string[];
  spendUsd: number | null;
  usageState?: UsageState;
}

export interface Status {
  policy?: PolicySummary;
  generatedAt: number;
  strategy: string;
  planner: string;
  mode: Mode;
  disabled: boolean;
  paused?: PauseState | null;
  modeHold?: ModeHold | null;
  calendarPace: boolean;
  warnings?: string[];
  accounts?: AccountStatus[];
  providers: ProviderStatus[];
  executors: { ranked: RankedExecutor[]; excluded: Excluded[]; tierFallback?: TierFallback & { runner: string } };
}