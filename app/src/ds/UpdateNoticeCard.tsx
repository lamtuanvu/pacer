import type { ComponentChildren } from "preact";
import { Button } from "./Button";

/** Nonmodal notification for a NoticeStack; appearance never moves keyboard focus. */
export function UpdateNoticeCard({ version, restart, later, busy, title = "Update ready", action = "Restart to update", detail, children }: {
  version: string; restart: () => void; later: () => void; busy: boolean; title?: string; action?: string; detail?: string; children?: ComponentChildren;
}) {
  return <aside className="pc-update-notice" aria-label="Desktop update" aria-busy={busy}>
    <div role="status" aria-live="polite"><strong>{title} · {version}</strong></div>
    <p>{detail ?? "Restart when you’re ready. Running tasks keep going or pause after about 2 minutes, then resume after the update."}</p>
    <div className="row-actions">
      <Button variant="primary" aria-disabled={busy} onClick={() => { if (!busy) restart(); }}>{action}</Button>
      <Button aria-disabled={busy} onClick={() => { if (!busy) later(); }}>Later</Button>
    </div>
    {busy && <p role="status">Sending request…</p>}
    {children}
  </aside>;
}
