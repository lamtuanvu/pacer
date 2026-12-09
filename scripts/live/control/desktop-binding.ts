/** Scripts-only desktop control binding: the sandbox-owned desktop this session launched. Never persists process ownership. */
import type { Session } from "../core";
import { ControlError } from "./contract";
import { sameProcess, type ProcessIdentity } from "./lease";
import type { OperationContext } from "./deadline";

export type ControlWindow = { pid: number; window_id: string; label: "main" | "tray"; client_id: string };
export interface DesktopControlBinding {
  source: "ordinary";
  identity: ProcessIdentity;
  appSha256: string;
  version?: string;
  windows?: ControlWindow[];
}
/** Every invocation is a fresh observation of the owned desktop process. */
export async function resolveDesktopControlBinding(session: Session, clock?: OperationContext): Promise<DesktopControlBinding> {
  clock?.check();
  if (!session.desktopIdentity || session.desktopPid !== session.desktopIdentity.pid) throw new ControlError("target_unavailable", "no sandbox-owned desktop is running");
  if (!await sameProcess(session.desktopIdentity)) throw new ControlError("stale_reference", "owned desktop process exited or restarted", "not_delivered");
  return { source: "ordinary", identity: { ...session.desktopIdentity }, appSha256: session.desktopSha256 ?? "" };
}
/** Window lists may change; process and image may not. */
export function assertSameControlBinding(before: DesktopControlBinding, after: DesktopControlBinding): void {
  const key = (b: DesktopControlBinding) => JSON.stringify([b.source, b.identity, b.appSha256, b.version, b.windows?.[0]?.client_id]);
  if (key(before) !== key(after)) throw new ControlError("stale_reference", "desktop control authority changed; resolve a fresh command", "not_delivered");
}
