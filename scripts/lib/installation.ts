/** Desktop installation identity helpers for live scripts (trimmed copy of the service's identity fingerprint; no src/ import). */
import { createHash } from "node:crypto";
import type { Installation } from "@pacer/view-model/wire/update-status";

export type { Installation };

/** Stable identity fingerprint; callers must independently verify every input's provenance. */
export function installationFingerprint(identity: Omit<Installation, "id" | "version">, binary: string, registrationText: string): string {
  const { appPath, bundleId, ownerUid, arch, pacerHome, port, serviceLabel, ownership } = identity;
  return createHash("sha256").update(JSON.stringify({ appPath, bundleId, ownerUid, arch, pacerHome, port, serviceLabel, ownership, binary, registrationText })).digest("hex");
}
