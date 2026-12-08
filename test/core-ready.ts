/**
 * Readiness probe for tests that start `pacer serve` and then talk to Core.
 *
 * The native front door answers `/v3/hello` itself while Core is down (200 with
 * `coreBuild: null`), and `/health` reports OK during its start grace, so neither
 * status alone means Core is serving. TypeScript's hello always names its build,
 * so a non-null `coreBuild` is the signal that requests will reach a live Core.
 */
export async function coreReady(base: string, token: string, timeoutMs = 500): Promise<boolean> {
  try {
    const response = await fetch(`${base}/v3/hello`, { headers: { Authorization: `Bearer ${token}` }, signal: AbortSignal.timeout(timeoutMs) });
    if (!response.ok) { await response.arrayBuffer(); return false; }
    const body = await response.json() as { coreBuild?: unknown };
    return body.coreBuild != null;
  } catch { return false; }
}
