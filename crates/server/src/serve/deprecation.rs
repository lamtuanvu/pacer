//! Protocol 2 deprecation (A4): RFC 9745 `Deprecation`, RFC 8594 `Sunset` and a
//! successor link on every `/v2` response. The values equal the TypeScript constants in
//! `src/api/deprecation.ts`; `test/api-v2-deprecation.test.ts` compares them.

use axum::{
    http::{HeaderValue, header},
    response::Response,
};

pub const V2_REMOVAL_RELEASE: &str = "0.23.0";
pub const V2_DEPRECATION: &str = "@1796342400";
pub const V2_SUNSET: &str = "Fri, 18 Dec 2026 00:00:00 GMT";
pub const V2_LINK: &str = "</v3/hello>; rel=\"successor-version\"";

/// `/v2` and its children only; `/v20/…` and `/app/v2` are not protocol 2.
pub fn is_v2_path(path: &str) -> bool {
    path == "/v2" || path.starts_with("/v2/")
}

pub fn mark(response: &mut Response) {
    let headers = response.headers_mut();
    headers.insert("deprecation", HeaderValue::from_static(V2_DEPRECATION));
    headers.insert("sunset", HeaderValue::from_static(V2_SUNSET));
    headers.insert(header::LINK, HeaderValue::from_static(V2_LINK));
}
