export type BuildDiagnostic = 'unverified' | 'mismatch' | 'legacy' | 'unknown';

/** Fixed desktop-owned copy: service claims are never rendered as markup or authority. */
export function ServiceBuildGuidance({ diagnostic, connected, serviceVersion, appUpdates }: { diagnostic: BuildDiagnostic; connected: boolean; serviceVersion?: string | null;
  /** The app has its own updater (ADR 0034), which pauses and resumes work instead of waiting for it. */ appUpdates?: boolean }) {
  // Claims match and the desktop is connected: there is no ownership or reconciliation problem to report.
  if (connected && diagnostic === 'unverified') return null;
  const detail = !connected ? 'Reconnecting; the service core descriptor comparison may be out of date.'
    : diagnostic === 'mismatch' ? 'The bundled and service core descriptor claims differ.'
    : diagnostic === 'unverified' ? 'The bundled and service core descriptor claims match.'
    : diagnostic === 'legacy' ? `The connected service${serviceVersion ? ` (${serviceVersion})` : ''} predates this build check, so its claims cannot be compared.`
    : 'The desktop could not compare the service core descriptor claims.';
  return <div role="status" aria-live="polite" aria-label="Service build guidance">
    <p>{detail} These claims are not verified; they do not prove the running service or app identity.</p>
    <p>Service reconciliation is unavailable. Identify who manages this installation. {appUpdates
      ? "Updating this app doesn't wait for running tasks or terminal sessions. Tasks in a service it manages pause and resume. A service installed another way isn't changed."
      : 'Finish active tasks and terminal sessions before updating or restarting; an older updater may restart immediately.'}</p>
    <p>Consult the installation documentation after identifying the owner. If this is an external service, leave it attached and ask its owner to manage it.</p>
  </div>;
}
