export type TokenFields = { input: boolean; output: boolean; cacheRead: boolean; cacheWrite: boolean };

export interface TokenReporting {
  /** At least one attempt supplied this field. */
  reported: TokenFields;
  /** Every attempt supplied this field; false for an empty roll-up. */
  complete: TokenFields;
}

export interface TokenSums { total: number; input: number; cacheRead: number; cacheWrite: number; output: number }

export interface TokenCounts { measuredAttempts: number; partialAttempts: number; unknownAttempts: number }

export interface TokenSplit extends TokenSums, TokenCounts, TokenReporting { agent: string; account: string | null; model: string | null; attempts: number }

export interface TokenRollup extends TokenSums, TokenCounts, TokenReporting {
  /** True when any attempt is unknown or partial: the sums are then a lower bound. */
  lowerBound: boolean;
  byExecutor: TokenSplit[];
  planner: { coverage: "unknown" };
  decision: { coverage: "unknown" };
}
