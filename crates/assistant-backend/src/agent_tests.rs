#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use crate::{Endpoint, Limits};
use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// What the fake openai-compatible server answers to one request.
#[derive(Clone)]
enum Script {
    Text(&'static str),
    Tool(&'static str, Value),
    Status(u16, &'static str),
    Hang,
}

/// The `Authorization` header and JSON body of each request the fake server received.
type Seen = Arc<Mutex<Vec<(Option<String>, Value)>>>;

struct Fake {
    base_url: String,
    seen: Seen,
}

fn completion(message: Value, finish: &str) -> Value {
    json!({"id": "c", "object": "chat.completion", "created": 1, "model": "m",
        "choices": [{"index": 0, "message": message, "finish_reason": finish}],
        "usage": {"prompt_tokens": 7, "completion_tokens": 3, "total_tokens": 10}})
}

async fn fake(script: Vec<Script>) -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    let mut script: VecDeque<Script> = script.into();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let reply = script.pop_front().unwrap_or(Script::Text("fallback"));
            let record = record.clone();
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut buf = [0u8; 8192];
                let (head, body) = loop {
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&raw).into_owned();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let len = head
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())?
                            })
                            .unwrap_or(0);
                        if body.len() >= len {
                            break (head.to_owned(), body[..len].to_owned());
                        }
                    }
                };
                let auth = head.lines().find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("authorization")
                        .then(|| v.trim().to_owned())
                });
                record
                    .lock()
                    .unwrap()
                    .push((auth, serde_json::from_str(&body).unwrap_or(Value::Null)));
                let (status, body) = match reply {
                    Script::Hang => {
                        let _ = stream.read(&mut buf).await;
                        return;
                    }
                    Script::Status(status, body) => (status, body.to_owned()),
                    Script::Text(text) => (
                        200,
                        completion(json!({"role": "assistant", "content": text}), "stop")
                            .to_string(),
                    ),
                    Script::Tool(name, args) => (
                        200,
                        completion(
                            json!({"role": "assistant", "content": "", "tool_calls": [
                                {"id": "call-1", "type": "function", "index": 0,
                                 "function": {"name": name, "arguments": args.to_string()}}]}),
                            "tool_calls",
                        )
                        .to_string(),
                    ),
                };
                let reply = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    Fake { base_url, seen }
}

#[derive(Default)]
struct Recorder {
    deltas: Mutex<Vec<(DeltaKind, String)>>,
    calls: Mutex<Vec<(String, Value)>>,
}

impl Host for Recorder {
    fn delta(&self, kind: DeltaKind, text: &str) {
        self.deltas.lock().unwrap().push((kind, text.to_owned()));
    }
    fn tool<'a>(&'a self, name: &'a str, args: Value) -> crate::ToolFuture<'a> {
        self.calls.lock().unwrap().push((name.to_owned(), args));
        Box::pin(async { Ok("<data tool=\"budget\">\n{\"mode\":\"normal\"}\n</data>".to_owned()) })
    }
}

fn request(base_url: &str, key: Option<&str>) -> Request {
    Request {
        turn_id: "turn-1".into(),
        model: "m1".into(),
        endpoint: Endpoint {
            api: Api::OpenaiCompatible,
            base_url: Some(base_url.to_owned()),
            key: key.map(str::to_owned),
        },
        system: "system".into(),
        digest: "digest".into(),
        tools: vec![ToolDef {
            name: "budget".into(),
            description: "Cached usage.".into(),
            parameters: json!({"type": "object", "properties": {}, "additionalProperties": false}),
        }],
        history: vec![
            (Role::User, "earlier".into()),
            (Role::Assistant, "answer".into()),
        ],
        message: "How is my budget?".into(),
        limits: Limits {
            max_input_tokens: 32_000,
            max_output_tokens: 800,
            max_tool_rounds: 3,
            deadline: Duration::from_secs(20),
        },
    }
}

#[tokio::test]
async fn a_tool_round_then_an_answer_streams_text_and_counts_usage() {
    let server = fake(vec![
        Script::Tool("budget", json!({})),
        Script::Text("All fine."),
    ])
    .await;
    let host = Arc::new(Recorder::default());
    let reply = reply(
        request(&server.base_url, Some("sk-test-key")),
        host.clone(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(reply.message, "All fine.");
    assert_eq!(reply.usage.coverage, Coverage::Measured);
    assert!(reply.usage.input > 0 && reply.usage.output > 0);
    assert_eq!(
        host.calls.lock().unwrap().as_slice(),
        [("budget".to_owned(), json!({}))]
    );
    let deltas = host.deltas.lock().unwrap().clone();
    assert!(
        deltas.contains(&(DeltaKind::Text, "All fine.".into())),
        "{deltas:?}"
    );
    let seen = server.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].0.as_deref(), Some("Bearer sk-test-key"));
    // The host's system text and digest travel as one system message, the history before the question.
    let messages = seen[0].1["messages"].as_array().unwrap().clone();
    let system = &messages[0]["content"];
    assert!(
        system == "system\n\ndigest" || system[0]["text"] == "system\n\ndigest",
        "{system}"
    );
    assert!(seen[0].1["max_tokens"].as_u64().is_some());
}

#[tokio::test]
async fn a_keyless_account_sends_no_authorization() {
    let server = fake(vec![Script::Text("ok")]).await;
    let host = Arc::new(Recorder::default());
    reply(
        request(&server.base_url, None),
        host,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(server.seen.lock().unwrap()[0].0, None);
}

#[tokio::test]
async fn a_rate_limit_fails_with_a_plain_reason_and_no_provider_text() {
    let server = fake(vec![Script::Status(
        429,
        "{\"error\":\"slow down sk-leaked-123\"}",
    )])
    .await;
    let failure = reply(
        request(&server.base_url, Some("k")),
        Arc::new(Recorder::default()),
        CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(failure, Failure::Provider(ErrorClass::RateLimited));
    assert_eq!(failure.to_string(), "The model call failed (rate limited).");
}

#[tokio::test]
async fn cancel_stops_a_hanging_model_call_at_once() {
    let server = fake(vec![Script::Hang]).await;
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        stop.cancel();
    });
    let started = Instant::now();
    let failure = reply(
        request(&server.base_url, Some("k")),
        Arc::new(Recorder::default()),
        cancel,
    )
    .await
    .unwrap_err();
    assert_eq!(failure, Failure::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn the_deadline_stops_a_hanging_model_call() {
    let server = fake(vec![Script::Hang]).await;
    let mut request = request(&server.base_url, Some("k"));
    request.limits.deadline = Duration::from_millis(300);
    let failure = reply(
        request,
        Arc::new(Recorder::default()),
        CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(failure, Failure::TimedOut);
}

#[tokio::test]
async fn anthropic_without_a_key_is_refused_before_any_call() {
    let mut request = request("http://127.0.0.1:1", None);
    request.endpoint.api = Api::Anthropic;
    let failure = reply(
        request,
        Arc::new(Recorder::default()),
        CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(matches!(failure, Failure::Invalid(_)));
}

#[test]
fn the_endpoint_debug_print_hides_the_key() {
    let endpoint = Endpoint {
        api: Api::OpenaiCompatible,
        base_url: None,
        key: Some("sk-secret".into()),
    };
    assert!(!format!("{endpoint:?}").contains("sk-secret"));
}

#[test]
fn the_class_comes_from_the_status_or_the_providers_error_type_never_from_other_digits() {
    let provider = |text: &str| {
        error_class(&PromptError::CompletionError(
            CompletionError::ProviderError(text.into()),
        ))
    };
    assert_eq!(provider("status 429"), ErrorClass::RateLimited);
    assert_eq!(provider("status 401"), ErrorClass::Auth);
    assert_eq!(provider("status 503"), ErrorClass::Provider);
    assert_eq!(provider("status 404"), ErrorClass::Unknown);
    // A port or any other number in the text decides nothing.
    assert_eq!(
        provider("error sending request for url (http://127.0.0.1:4290/v1)"),
        ErrorClass::Unknown
    );
    assert_eq!(
        provider("{\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\"}}"),
        ErrorClass::RateLimited
    );
    assert_eq!(
        provider("{\"status\":\"UNAUTHENTICATED\"}"),
        ErrorClass::Auth
    );
}
