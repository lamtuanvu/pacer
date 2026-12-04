export type Ownership = "managed" | "attached";

export type UpdatePhase = "idle" | "checking" | "downloading" | "ready" | "waiting" |
  "reserved" | "installing" | "verifying" | "complete" | "rolling-back" |
  "restored" | "error" | "recovery-failed";

export type Blocker = { kind: "task" | "session" | "launch" | "operation"; id: string; label: string };

export type Installation = {
  id: string; appPath: string; bundleId: string; ownerUid: number;
  arch: "aarch64" | "x86_64"; pacerHome: string; port: number;
  serviceLabel: string; ownership: Ownership; version: string;
};

export type Candidate = {
  version: string; arch: Installation["arch"]; sha256: string;
  signature: string; url: string; protocolMajors: number[];
  rollbackCompatible: boolean; notes: string;
};

export type UpdateAction = "check" | "download" | "restart" | "cancel" | "configure" | "adopt";

/** Private, append-only idempotency ledger. It is never included in public status. */
export type RequestReceipt = {
  requestId: string; action: UpdateAction; fingerprint: string; transactionId: string | null;
};

export type UpdateRecord = {
  schema: 1; installationId: string; revision: number; phase: UpdatePhase;
  candidate: Candidate | null; transactionId: string | null;
  requestId: string | null; requestedBy: string | null; requesterBootId: string | null;
  autoDownload: boolean; checkedAt: number | null; blockers: Blocker[];
  downloadedBytes: number; totalBytes: number | null; failedVersion: string | null;
  error: { code: string; message: string; hint?: string } | null;
  requestHistory: RequestReceipt[];
};

export type AdoptionStatus = { phase: "available" | "waiting" | "reserved" | "installing" | "verifying" | "committed" | "restored" | "recovery-failed" | "cancelled"; revision: number; previousInstallationId: string; resultingInstallationId: string | null; currentServiceExecutable: string; replacementServiceExecutable: string; serviceLabel: string; port: number; blockers: Blocker[]; error: {code:string;message:string} | null };

export type UpdateStatus = Pick<UpdateRecord, "installationId" | "revision" | "phase" |
  "transactionId" | "autoDownload" | "checkedAt" | "blockers" | "downloadedBytes" |
  "totalBytes" | "error"> & {
    current: string; target: string | null; releaseNotes: string | null;
    adoption?: AdoptionStatus; ownership: Ownership; actions: ("check" | "download" | "restart" | "cancel" | "retry" | "adopt" | "adoptCancel" | "configure")[];
  };
