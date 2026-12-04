/** The one primary fix for a warning or failure. The server decides it; clients render it. */
export interface Remedy {
  kind: "auto" | "review" | "user" | "agent" | "internal";
  /** Button text: a verb and its object. */
  label: string;
  /** A registered operation; consent-gated operations keep their own consent step. */
  op?: string;
  /** Validated by the operation's schema at call time; never carries consent. */
  params?: Record<string, unknown>;
  /**
   * Set when `op` requires consent. The client must show what will change and send
   * `consent: true` after the user's click; the remedy never grants it.
   */
  consent?: true;
  /** `user` remedies only: https or x-apple.systempreferences: links. */
  url?: string;
  /** Optional caption for system settings remedies. */
  caption?: string;
  secondary?: { label: string; op?: string; params?: Record<string, unknown>; consent?: true; url?: string };
}

export interface Check {
  name: string;
  level: "ok" | "warn" | "fail" | "info";
  detail: string;
  /** Free text for the CLI and older clients; new clients use `remedy` when present. */
  fix?: string;
  evidence?: "configured" | "tested" | "unverified";
  remedy?: Remedy;
  /** Unix seconds when the evidence test was acknowledged; structured for relative-time captions. */
  tested_at?: number;
}
