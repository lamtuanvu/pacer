//! The public model catalog (`src/endpoints/catalog.ts`): fetched from one
//! fixed https URL, cached 24 hours under `cache/models.json`, and used stale
//! when the fetch fails.

use crate::net::{NetFailure, Transport, UreqTransport, plain_http_allowed};
use pacer_foundation::Ctx;
use serde_json::{Map, Value, json};
use std::time::Duration;

pub const CATALOG_URL: &str = "https://models.dev/api.json";
/// A cached catalog older than this is refreshed.
pub const MAX_AGE_S: f64 = 24.0 * 3600.0;
const TIMEOUT: Duration = Duration::from_secs(10);
/// The public catalog is a few MiB; anything past this is not a catalog.
const MAX_CATALOG_BYTES: usize = 32 * 1024 * 1024;

/// A parsed catalog: `providers` maps a provider id to
/// `{id, name, env, api, models: [{id, name, toolCall, input, output, context,
/// outputLimit, costIn, costOut, release}]}`.
#[derive(Debug, Clone)]
pub struct Catalog {
    pub providers: Map<String, Value>,
    pub fetched_at: f64,
    pub stale: bool,
}

/// The catalog URL: fixed, except in test builds, which may name a local stub.
fn catalog_url(ctx: &Ctx) -> String {
    #[cfg(any(test, feature = "test-seams"))]
    if let Some(url) = ctx
        .env
        .get("PACER_TEST_CATALOG_URL")
        .filter(|u| !u.is_empty())
    {
        return url.clone();
    }
    let _ = ctx;
    CATALOG_URL.to_owned()
}

fn nonneg(value: &Value) -> Value {
    match value.as_f64() {
        Some(n) if n.is_finite() && n >= 0.0 => value.clone(),
        _ => Value::Null,
    }
}

/// `num(v) || null`: zero is "not a limit".
fn limit(value: &Value) -> Value {
    match nonneg(value) {
        Value::Number(n) if n.as_f64() == Some(0.0) => Value::Null,
        other => other,
    }
}

fn strings(value: &Value) -> Vec<Value> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v.is_string())
        .cloned()
        .collect()
}

fn obj<'a>(value: &'a Value, key: &str) -> Option<&'a Map<String, Value>> {
    value.get(key).and_then(Value::as_object)
}

/// `parseCatalog`.
#[must_use]
pub fn parse_catalog(raw: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(raw) = raw.as_object() else {
        return out;
    };
    for (key, provider) in raw {
        let Some(models) = obj(provider, "models") else {
            continue;
        };
        let id = provider["id"].as_str().unwrap_or(key).to_owned();
        let models: Vec<Value> = models
            .iter()
            .filter(|(_, m)| m.is_object())
            .map(|(mid, m)| {
                let empty = Map::new();
                let modalities = obj(m, "modalities").unwrap_or(&empty);
                let limits = obj(m, "limit").unwrap_or(&empty);
                let cost = obj(m, "cost").unwrap_or(&empty);
                let get =
                    |map: &Map<String, Value>, k: &str| map.get(k).cloned().unwrap_or(Value::Null);
                json!({
                    "id": m["id"].as_str().unwrap_or(mid),
                    "name": m["name"].as_str().unwrap_or(mid),
                    "toolCall": m["tool_call"] == true,
                    "input": strings(&get(modalities, "input")),
                    "output": strings(&get(modalities, "output")),
                    "context": limit(&get(limits, "context")),
                    "outputLimit": limit(&get(limits, "output")),
                    "costIn": nonneg(&get(cost, "input")),
                    "costOut": nonneg(&get(cost, "output")),
                    "release": m["release_date"].as_str().map_or(Value::Null, |s| json!(s)),
                })
            })
            .collect();
        out.insert(
            id.clone(),
            json!({
                "id": id,
                "name": provider["name"].as_str().unwrap_or(&id),
                "env": strings(&provider["env"]),
                "api": provider["api"].as_str().map_or(Value::Null, |s| json!(s)),
                "models": models,
            }),
        );
    }
    out
}

fn well_formed(provider: &Value) -> bool {
    let texts = |m: &Value, k: &str| {
        m[k].as_array()
            .is_some_and(|items| items.iter().all(Value::is_string))
    };
    let nullable_num = |v: &Value| v.is_null() || v.is_number();
    provider["id"].is_string()
        && provider["name"].is_string()
        && provider["models"].as_array().is_some_and(|models| {
            models.iter().all(|m| {
                m["id"].is_string()
                    && m["name"].is_string()
                    && m["toolCall"].is_boolean()
                    && texts(m, "input")
                    && texts(m, "output")
                    && ["context", "outputLimit", "costIn", "costOut"]
                        .iter()
                        .all(|k| m.get(*k).is_some_and(nullable_num))
                    && m.get("release")
                        .is_some_and(|v| v.is_null() || v.is_string())
            })
        })
}

/// The cached catalog at any age; `None` when absent or not in the shape the
/// reader accepts.
#[must_use]
pub fn read_cached(ctx: &Ctx) -> Option<Catalog> {
    let cache: Value =
        pacer_foundation::fsutil::read_json(&ctx.pacer_home.join("cache").join("models.json"))?;
    let fetched_at = cache["fetchedAt"].as_f64()?;
    let providers = cache["providers"].as_object()?;
    providers.values().all(well_formed).then(|| Catalog {
        providers: providers.clone(),
        fetched_at,
        stale: ctx.now - fetched_at >= MAX_AGE_S,
    })
}

fn write_cache(ctx: &Ctx, providers: &Map<String, Value>) {
    let body = json!({"fetchedAt": ctx.now, "providers": providers});
    if let Ok(bytes) = serde_json::to_vec(&body) {
        // Best effort, as in TypeScript: a failed cache write never fails a listing.
        let _ = pacer_foundation::fsutil::write_private(
            &ctx.pacer_home.join("cache").join("models.json"),
            &bytes,
        );
    }
}

/// `loadCatalog` over `transport`: a fresh cache, else a fetch, else the stale
/// cache, else nothing.
pub fn load_with(ctx: &Ctx, transport: &dyn Transport) -> Option<Catalog> {
    let cached = read_cached(ctx);
    if let Some(fresh) = cached.as_ref().filter(|c| !c.stale) {
        return Some(fresh.clone());
    }
    match fetch(ctx, transport) {
        Some(providers) => {
            write_cache(ctx, &providers);
            Some(Catalog {
                providers,
                fetched_at: ctx.now,
                stale: false,
            })
        }
        None => cached.map(|c| Catalog { stale: true, ..c }),
    }
}

fn fetch(ctx: &Ctx, transport: &dyn Transport) -> Option<Map<String, Value>> {
    let url = catalog_url(ctx);
    let parsed = url::Url::parse(&url).ok()?;
    let allowed = match parsed.scheme() {
        "https" => true,
        "http" => parsed.host().is_some_and(|h| plain_http_allowed(&h)),
        _ => false,
    };
    if !allowed || !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let response = transport
        .get(&url, None, TIMEOUT, MAX_CATALOG_BYTES)
        .map_err(|_: NetFailure| ())
        .ok()?;
    if !(200..300).contains(&response.status) {
        return None;
    }
    let providers = parse_catalog(&serde_json::from_slice::<Value>(&response.body).ok()?);
    (!providers.is_empty()).then_some(providers)
}

/// [`load_with`] over the network. Blocking: call from `spawn_blocking`.
#[must_use]
pub fn load(ctx: &Ctx) -> Option<Catalog> {
    load_with(ctx, &UreqTransport)
}
