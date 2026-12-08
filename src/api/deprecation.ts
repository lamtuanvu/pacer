/**
 * Protocol 2 deprecation (A4). Every `/v2` response carries RFC 9745 `Deprecation`,
 * RFC 8594 `Sunset` and a successor link; `hello` names the removal release.
 * The Rust front door uses the same values (crates/server/src/serve/deprecation.rs).
 */

/** The release that removes `/v2` (A4b). One minor-release window after A4 ships. */
export const V2_REMOVAL_RELEASE = "0.23.0";

/** 00:00 UTC of the A4 merge date, in Unix seconds (RFC 9745 `@<seconds>`). */
export const V2_DEPRECATED_AT = Date.UTC(2026, 11, 4) / 1000;

const SUNSET_AFTER_DAYS = 14;

export const V2_HEADERS = {
  Deprecation: `@${V2_DEPRECATED_AT}`,
  // Date#toUTCString is the IMF-fixdate form RFC 8594 requires.
  Sunset: new Date((V2_DEPRECATED_AT + SUNSET_AFTER_DAYS * 86400) * 1000).toUTCString(),
  Link: '</v3/hello>; rel="successor-version"',
} as const;

/** True for `/v2` and its children; `/v20/…` and `/app/v2` are not protocol 2. */
export function isV2Path(pathname: string): boolean {
  return pathname === "/v2" || pathname.startsWith("/v2/");
}

/** Adds the deprecation headers to a response in place and returns it. */
export function markV2(response: Response): Response {
  response.headers.set("Deprecation", V2_HEADERS.Deprecation);
  response.headers.set("Sunset", V2_HEADERS.Sunset);
  response.headers.set("Link", V2_HEADERS.Link);
  return response;
}

/**
 * Wraps a `Bun.serve` options object so every `/v2` answer carries the deprecation headers,
 * including early rejections (401/403/421). Upgrades return no Response and pass through untouched.
 */
export function withV2Deprecation<T extends { fetch: (req: Request, server: never) => unknown }>(options: T): T {
  const fetch = options.fetch as (req: Request, server: never) => Promise<unknown>;
  return {
    ...options,
    fetch: async (req: Request, server: never) => {
      const response = await fetch(req, server);
      return response instanceof Response && isV2Path(new URL(req.url).pathname) ? markV2(response) : response;
    },
  };
}
