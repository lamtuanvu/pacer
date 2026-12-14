use super::{KeyLookup, bounded_state, http};
use crate::classify::{Answer, Classifier, Decision};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

/// An OpenAI-compatible chat endpoint (`plugins/pacer-classify/ollama.ts`), local by default.
pub struct Ollama {
    /// `None`: the configured URL is invalid and every ask fails.
    pub(super) base_url: Option<String>,
    pub(super) model: String,
    pub(super) max_tokens: u64,
    /// The key's name; a name with no key set means an anonymous request, as in TypeScript.
    pub(super) key_name: Option<String>,
    pub(super) keys: Arc<dyn KeyLookup>,
}

fn field(question: &Value) -> &'static str {
    match question["type"].as_str() {
        Some("choice") => "choice",
        Some("score") => "score",
        _ => "answer",
    }
}

fn schema(question: &Value) -> Value {
    let property = match question["type"].as_str() {
        Some("choice") => json!({"type": "string",
            "enum": question["criteria"].as_object().map(|c| c.keys().collect::<Vec<_>>()).unwrap_or_default()}),
        Some("score") => {
            json!({"type": "number", "minimum": question["min"], "maximum": question["max"]})
        }
        _ => json!({"type": "boolean"}),
    };
    let name = field(question);
    json!({"type": "object",
        "properties": {name: property, "confidence": {"type": "number", "minimum": 0, "maximum": 1}},
        "required": [name, "confidence"], "additionalProperties": false})
}

fn prompt(question: &Value, state: &str) -> String {
    let criteria = match question["type"].as_str() {
        Some("choice") => format!("Criteria: {}", question["criteria"]),
        Some("score") => format!(
            "Score must be between {} and {}.",
            question["min"], question["max"]
        ),
        _ => "Answer must be a boolean.".to_owned(),
    };
    format!(
        "{}\n{criteria}\nReturn only JSON with {} and confidence (a number between 0 and 1).\nState:\n{state}",
        question["instructions"].as_str().unwrap_or_default(),
        field(question)
    )
}

/// `parseLocalAnswer`: bare or fenced JSON with the answer field and a confidence in [0, 1].
fn parse_answer(question: &Value, content: &str) -> Result<(Value, f64), String> {
    static FENCE: OnceLock<Regex> = OnceLock::new();
    let fence = FENCE.get_or_init(|| {
        Regex::new(r"(?is)^```(?:json)?\s*\n?(.*?)\n?```$")
            .unwrap_or_else(|e| panic!("fence pattern: {e}"))
    });
    let trimmed = content.trim();
    let body = fence
        .captures(trimmed)
        .and_then(|c| c.get(1))
        .map_or(trimmed, |m| m.as_str().trim());
    let raw: Value = serde_json::from_str(body).map_err(|_| "answer is not JSON".to_owned())?;
    let data = raw
        .as_object()
        .ok_or("Expected a JSON answer object".to_owned())?;
    let confidence = data
        .get("confidence")
        .and_then(Value::as_f64)
        .filter(|c| (0.0..=1.0).contains(c))
        .ok_or("Confidence must be a number between 0 and 1".to_owned())?;
    let value = data.get(field(question)).cloned().unwrap_or(Value::Null);
    match question["type"].as_str() {
        Some("choice") => {
            let ok = value
                .as_str()
                .is_some_and(|v| question["criteria"].get(v).is_some());
            if !ok {
                return Err("Choice must be one of the criteria".into());
            }
        }
        Some("score") => {
            let (min, max) = (
                question["min"].as_f64().unwrap_or(0.0),
                question["max"].as_f64().unwrap_or(1.0),
            );
            if !value.as_f64().is_some_and(|n| n >= min && n <= max) {
                return Err(format!("Score must be a number between {min} and {max}"));
            }
        }
        _ => {
            if !value.is_boolean() {
                return Err("Answer must be a boolean".into());
            }
        }
    }
    Ok((value, confidence))
}

impl Classifier for Ollama {
    fn id(&self) -> &str {
        "ollama"
    }
    fn external(&self) -> bool {
        self.base_url
            .as_deref()
            .is_none_or(|u| !http::is_local_url(u))
    }
    fn ask(&self, state: &Value, decision: Decision, timeout: Duration) -> Result<Answer, String> {
        let question = decision.question();
        let base = self.base_url.as_deref().ok_or(super::INVALID_BASE_URL)?;
        let key = match &self.key_name {
            Some(name) => self.keys.key(name)?,
            None => None,
        };
        let started = Instant::now();
        let reply = http::post_json(
            &http::join_url(base, "/chat/completions"),
            &json!({"model": self.model, "temperature": 0, "stream": false,
                "max_tokens": self.max_tokens,
                "messages": [{"role": "user", "content": prompt(&question, &bounded_state(state))}],
                "response_format": {"type": "json_schema",
                    "json_schema": {"name": question["id"], "schema": schema(&question)}}}),
            timeout,
            key.as_deref(),
        )?;
        let content = reply["choices"][0]["message"]["content"]
            .as_str()
            .ok_or("Missing chat completion message content")?;
        let (value, confidence) = parse_answer(&question, content)?;
        Ok(Answer {
            value,
            confidence,
            probabilities: None,
            latency_ms: started.elapsed().as_millis() as f64,
            cost_usd: 0.0,
        })
    }
}
