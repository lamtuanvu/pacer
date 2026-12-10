//! S2.6 endpoint network operations against local stub servers only.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use pacer_endpoints::net::{NetFailure, Response, Transport};
use pacer_endpoints::{
    DiscoveredModel, Discovery, Secret, catalog, discover_models, discover_with,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use support::stub_http::{Reply, serve};

const T: Duration = Duration::from_secs(5);

fn key() -> Secret {
    Secret::new(support::KEY)
}

fn failed(d: &Discovery) -> (&'static str, String) {
    match d {
        Discovery::Failed { error, detail } => (error, detail.clone()),
        Discovery::Listed(m) => panic!("listed {m:?}"),
    }
}

#[test]
fn a_listing_has_context_sizes_and_the_key_is_only_the_bearer_header() {
    let stub = serve(|_| {
        Reply::json(
            200,
            r#"{"data":[
              {"id":"a","display_name":"Alpha","context_length":32000,"max_output_tokens":4096,"tools":true},
              {"id":"b","max_model_len":8192},
              {"model":"c","model_info":{"llama.context_length":4096}},
              {"id":"a"},{"id":"  "},{"id":7},"junk",
              {"name":"d","context_window":0}]}"#,
        )
    });
    let found = discover_models(&format!("{}/v1/", stub.url()), Some(&key()), T);
    let Discovery::Listed(models) = &found else {
        panic!("{found:?}")
    };
    assert_eq!(
        models[0],
        DiscoveredModel {
            id: "a".into(),
            name: Some("Alpha".into()),
            context: Some(32000),
            output: Some(4096),
            tools: Some(true)
        }
    );
    assert_eq!(models[1].context, Some(8192));
    assert_eq!(models[2].id, "c");
    assert_eq!(models[2].context, Some(4096));
    assert_eq!(models.len(), 4, "duplicates, blanks and junk are skipped");
    assert_eq!(models[3].id, "d");
    assert_eq!(models[3].context, None);
    let seen = stub.requests();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].request_line, "GET /v1/models HTTP/1.1");
    assert_eq!(
        seen[0].header("authorization"),
        Some(format!("Bearer {}", support::KEY).as_str())
    );
    assert!(
        !seen[0].request_line.contains(support::KEY),
        "never in the URL"
    );
    assert!(!found.to_json().to_string().contains(support::KEY));
}

#[test]
fn a_keyless_endpoint_sends_no_authorization_header() {
    let stub = serve(|_| Reply::json(200, r#"{"models":[{"id":"x"}]}"#));
    assert!(matches!(
        discover_models(&stub.url(), None, T),
        Discovery::Listed(m) if m.len() == 1
    ));
    assert!(stub.requests()[0].header("authorization").is_none());
}

#[test]
fn statuses_map_to_refused_not_listed_and_invalid_response() {
    for (status, body, error) in [
        (401, "{}", "refused"),
        (403, "{}", "refused"),
        (404, "{}", "not_listed"),
        (200, "not json", "invalid_response"),
        (200, r#"{"object":"x"}"#, "not_listed"),
        (500, "boom", "http_error"),
    ] {
        let stub = serve(move |_| Reply::json(status, body));
        let (code, detail) = failed(&discover_models(&stub.url(), Some(&key()), T));
        assert_eq!(code, error, "status {status}");
        assert!(!detail.contains(support::KEY));
        assert!(!detail.contains("boom"), "a body is never a diagnostic");
    }
}

#[test]
fn an_echoed_key_makes_the_answer_invalid() {
    let stub = serve(|_| Reply::json(200, &format!(r#"{{"data":[{{"id":"{}"}}]}}"#, support::KEY)));
    let (code, detail) = failed(&discover_models(&stub.url(), Some(&key()), T));
    assert_eq!(code, "invalid_response");
    assert!(!detail.contains(support::KEY));
}

#[test]
fn a_utf8_bom_is_stripped() {
    let stub = serve(|_| {
        let mut r = Reply::json(200, "");
        r.body = b"\xef\xbb\xbf{\"data\":[{\"id\":\"m\"}]}".to_vec();
        r
    });
    assert!(matches!(
        discover_models(&stub.url(), None, T),
        Discovery::Listed(_)
    ));
}

#[test]
fn redirects_are_never_followed_so_the_key_stays_with_its_host() {
    let target = serve(|_| Reply::json(200, r#"{"data":[]}"#));
    let target_url = format!("{}/models", target.url());
    let stub = serve(move |_| {
        let mut r = Reply::json(302, "");
        r.headers.push(("Location".into(), target_url.clone()));
        r
    });
    let (code, _) = failed(&discover_models(&stub.url(), Some(&key()), T));
    assert_eq!(code, "http_error");
    assert!(
        target.requests().is_empty(),
        "the redirect target saw no request"
    );
}

#[test]
fn a_slow_endpoint_times_out_and_an_oversized_body_is_refused() {
    let slow = serve(|_| {
        let mut r = Reply::json(200, "{}");
        r.delay = Duration::from_secs(3);
        r
    });
    let started = std::time::Instant::now();
    let (code, _) = failed(&discover_models(
        &slow.url(),
        None,
        Duration::from_millis(300),
    ));
    assert_eq!(code, "timeout");
    assert!(started.elapsed() < Duration::from_secs(2));
    let big = serve(|_| {
        let mut r = Reply::json(200, "");
        r.body = vec![b' '; 5 * 1024 * 1024];
        r
    });
    let (code, _) = failed(&discover_models(&big.url(), None, T));
    assert_eq!(code, "invalid_response");
}

#[test]
fn nothing_listening_is_unreachable_with_fixed_text() {
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let (code, detail) = failed(&discover_models(
        &format!("http://127.0.0.1:{port}"),
        Some(&key()),
        T,
    ));
    assert_eq!(code, "unreachable");
    assert!(!detail.contains(&port.to_string()));
}

struct Counting(AtomicUsize);
impl Transport for Counting {
    fn get(
        &self,
        _: &str,
        _: Option<&Secret>,
        _: Duration,
        _: usize,
    ) -> Result<Response, NetFailure> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(NetFailure::Unreachable)
    }
}

#[test]
fn plain_http_is_refused_without_a_request_unless_the_host_is_local_or_private() {
    let refused = [
        "http://example.com/v1",
        "http://8.8.8.8/v1",
        "http://172.32.0.1/v1",
        "http://[2001:db8::1]/v1",
        "http://studio.local/v1",
        "http://user:pw@127.0.0.1/v1",
        "ftp://127.0.0.1/v1",
        "not a url",
    ];
    let transport = Counting(AtomicUsize::new(0));
    for url in refused {
        let (code, detail) = failed(&discover_with(&transport, url, Some(&key()), T));
        assert_eq!(code, "invalid_url", "{url}");
        assert!(!detail.contains("pw"));
    }
    assert_eq!(
        transport.0.load(Ordering::SeqCst),
        0,
        "no request for a refused URL"
    );
    for url in [
        "http://127.0.0.1:1/v1",
        "http://localhost/v1",
        "http://10.1.2.3/v1",
        "http://172.16.0.9/v1",
        "http://192.168.1.2/v1",
        "http://169.254.1.1/v1",
        "http://[::1]/v1",
        "http://[fd00::1]/v1",
        "https://example.com/v1",
    ] {
        let before = transport.0.load(Ordering::SeqCst);
        let (code, _) = failed(&discover_with(&transport, url, None, T));
        assert_eq!(code, "unreachable", "{url}");
        assert_eq!(
            transport.0.load(Ordering::SeqCst),
            before + 1,
            "{url} reaches the transport"
        );
    }
}

#[test]
fn https_to_a_plain_http_stub_fails_without_a_downgrade() {
    let stub = serve(|_| Reply::json(200, r#"{"data":[]}"#));
    let (code, _) = failed(&discover_models(
        &format!("https://127.0.0.1:{}", stub.port),
        Some(&key()),
        Duration::from_secs(1),
    ));
    // The stub never speaks TLS: the handshake fails or stalls, and no HTTP
    // request (so no Authorization header) is ever sent to it.
    assert!(matches!(code, "unreachable" | "timeout"), "{code}");
    assert!(stub.requests().is_empty());
}

fn catalog_json() -> &'static str {
    r#"{"acme":{"id":"acme","name":"Acme","env":["ACME_KEY"],"api":"https://x/v1","models":{
        "m1":{"id":"m1","name":"M One","tool_call":true,"modalities":{"input":["text"],"output":["text"]},
              "limit":{"context":64000,"output":0},"cost":{"input":1.5,"output":-1},"release_date":"2026-01-01"},
        "m2":"junk"}},"bad":{"id":"bad"}}"#
}

#[test]
fn the_catalog_is_fetched_cached_and_the_stale_copy_survives_an_outage() {
    let stub = serve(|_| Reply::json(200, catalog_json()));
    let fx = support::Fixture::new();
    let mut ctx = fx.ctx.clone();
    ctx.env.insert(
        "PACER_TEST_CATALOG_URL".into(),
        format!("{}/api.json", stub.url()),
    );
    let first = catalog::load(&ctx).expect("fetched");
    assert!(!first.stale);
    let m = &first.providers["acme"]["models"][0];
    assert_eq!(m["context"], 64000);
    assert_eq!(
        m["outputLimit"],
        serde_json::Value::Null,
        "a 0 limit is no limit"
    );
    assert_eq!(m["costOut"], serde_json::Value::Null);
    assert_eq!(m["toolCall"], true);
    assert_eq!(
        first.providers["acme"]["models"].as_array().unwrap().len(),
        1
    );
    assert!(
        !first.providers.contains_key("bad"),
        "no models object: skipped"
    );
    // Fresh cache: no second request.
    let again = catalog::load(&ctx).unwrap();
    assert!(!again.stale);
    assert_eq!(stub.requests().len(), 1);
    // A day later the host is down: the stale list is used.
    let mut later = ctx.clone();
    later.now += catalog::MAX_AGE_S + 10.0;
    later.env.insert(
        "PACER_TEST_CATALOG_URL".into(),
        "http://127.0.0.1:1/api.json".into(),
    );
    let stale = catalog::load(&later).expect("stale cache");
    assert!(stale.stale);
    assert_eq!(stale.providers["acme"]["name"], "Acme");
    // No cache and no host: nothing.
    let empty = support::Fixture::new();
    let mut ctx = empty.ctx.clone();
    ctx.env.insert(
        "PACER_TEST_CATALOG_URL".into(),
        "http://127.0.0.1:1/api.json".into(),
    );
    assert!(catalog::load(&ctx).is_none());
    let mode = std::fs::metadata(fx.ctx.pacer_home.join("cache/models.json"))
        .unwrap()
        .permissions();
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(mode.mode() & 0o777, 0o600);
}

#[test]
fn local_servers_honor_the_test_ports_only_when_both_are_valid() {
    let fx = support::Fixture::new();
    let mut ctx = fx.ctx.clone();
    let urls = |ctx: &pacer_foundation::Ctx| -> Vec<String> {
        pacer_endpoints::local::local_servers(ctx)
            .into_iter()
            .map(|s| s.base_url)
            .collect()
    };
    assert_eq!(
        urls(&ctx),
        ["http://127.0.0.1:11434/v1", "http://127.0.0.1:1234/v1"]
    );
    ctx.env
        .insert("PACER_TEST_LOCAL_SERVER_PORTS".into(), "5,6".into());
    assert_eq!(
        urls(&ctx),
        ["http://127.0.0.1:5/v1", "http://127.0.0.1:6/v1"]
    );
    ctx.env
        .insert("PACER_TEST_LOCAL_SERVER_PORTS".into(), "5,x".into());
    assert_eq!(urls(&ctx)[0], "http://127.0.0.1:11434/v1");
}
