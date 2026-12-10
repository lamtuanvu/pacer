use super::{KeyLookup, bounded_state, http};
use crate::classify::{Answer, Classifier, Decision};
use serde_json::{Map, Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// The hosted classifier (`plugins/pacer-classify/jev.ts`): always `external`, bearer key by name.
pub struct Hosted {
    /// `None`: the configured URL is invalid and every ask fails.
    pub(super) base_url: Option<String>,
    pub(super) model: String,
    pub(super) key_name: String,
    pub(super) usd_per_mtok_in: Option<f64>,
    pub(super) usd_per_mtok_out: Option<f64>,
    pub(super) keys: Arc<dyn KeyLookup>,
}

fn wire_type(question: &Value) -> &str {
    match question["type"].as_str() {
        Some("yesno") => "probability",
        Some(other) => other,
        None => "",
    }
}

fn request(state: &str, question: &Value, model: &str) -> Value {
    let criteria = match question["type"].as_str() {
        Some("choice") => question["criteria"].clone(),
        Some("score") => json!({"min": format!("{} is the lowest score", question["min"]),
            "max": format!("{} is the highest score", question["max"])}),
        _ => json!({"yes": "The answer is yes", "no": "The answer is no"}),
    };
    let id = question["id"].as_str().unwrap_or_default();
    let mut questions = Map::new();
    questions.insert(
        id.to_owned(),
        json!({"type": wire_type(question), "instructions": question["instructions"], "criteria": criteria}),
    );
    json!({"state": state, "model": model, "questions": questions})
}

fn probability(value: &Value, name: &str) -> Result<f64, String> {
    value
        .as_f64()
        .filter(|n| (0.0..=1.0).contains(n))
        .ok_or_else(|| format!("Invalid hosted {name}: expected [0,1]"))
}

/// `mapJevAnswer`.
fn map_answer(question: &Value, raw: &Value) -> Result<Answer, String> {
    let answer = raw.as_object().ok_or("Invalid hosted answer object")?;
    if answer.get("type").and_then(Value::as_str) != Some(wire_type(question)) {
        return Err("Invalid hosted answer type".into());
    }
    let stated = match answer.get("confidence") {
        None | Some(Value::Null) => None,
        Some(c) => Some(probability(c, "confidence")?),
    };
    let make = |value: Value, probabilities: Option<Value>, confidence: f64| Answer {
        value,
        confidence,
        probabilities,
        latency_ms: 0.0,
        cost_usd: 0.0,
    };
    match question["type"].as_str() {
        Some("choice") => {
            let choice = answer
                .get("choice")
                .and_then(Value::as_str)
                .filter(|c| question["criteria"].get(*c).is_some())
                .ok_or("Invalid hosted choice")?;
            let mut probabilities = None;
            let mut best = 0.0_f64;
            if let Some(map) = answer.get("probabilities").filter(|p| !p.is_null()) {
                let map = map.as_object().ok_or("Invalid hosted answer object")?;
                let mut out = Map::new();
                for (k, v) in map {
                    let p = probability(v, "choice probability")?;
                    best = best.max(p);
                    out.insert(k.clone(), json!(p));
                }
                probabilities = Some(Value::Object(out));
            }
            Ok(make(json!(choice), probabilities, stated.unwrap_or(best)))
        }
        Some("score") => {
            let score = answer
                .get("score")
                .and_then(Value::as_f64)
                .ok_or("Invalid hosted score")?;
            let (min, max) = (
                question["min"].as_f64().unwrap_or(0.0),
                question["max"].as_f64().unwrap_or(1.0),
            );
            Ok(make(
                json!(score.clamp(min, max)),
                None,
                stated.unwrap_or(0.5),
            ))
        }
        _ => {
            let p = probability(
                answer.get("probability").unwrap_or(&Value::Null),
                "probability",
            )?;
            Ok(make(
                json!(p >= 0.5),
                Some(json!({"yes": p, "no": 1.0 - p})),
                stated.unwrap_or_else(|| p.max(1.0 - p)),
            ))
        }
    }
}

impl Classifier for Hosted {
    fn id(&self) -> &str {
        "jev"
    }
    fn external(&self) -> bool {
        true
    }
    fn ask(&self, state: &Value, decision: Decision, timeout: Duration) -> Result<Answer, String> {
        let question = decision.question();
        let base = self.base_url.as_deref().ok_or(super::INVALID_BASE_URL)?;
        // No key, no request: the task text never leaves the machine without one.
        let Some(key) = self.keys.key(&self.key_name)? else {
            return Err(format!("Missing API key: {}", self.key_name));
        };
        let started = Instant::now();
        let reply = http::post_json(
            &http::join_url(base, "/v1/systemone"),
            &request(&bounded_state(state), &question, &self.model),
            timeout,
            Some(&key),
        )?;
        let id = question["id"].as_str().unwrap_or_default();
        let raw = reply["answers"]
            .get(id)
            .ok_or("Missing hosted answer".to_owned())?;
        let mut answer = map_answer(&question, raw)?;
        answer.latency_ms = started.elapsed().as_millis() as f64;
        if let (Some(price_in), Some(price_out)) = (self.usd_per_mtok_in, self.usd_per_mtok_out) {
            let usage = &reply["usage"];
            let tokens = |k: &str| usage[k].as_f64().filter(|n| n.is_finite() && *n >= 0.0);
            if let (Some(input), Some(output)) = (tokens("input_tokens"), tokens("output_tokens")) {
                answer.cost_usd = (input * price_in + output * price_out) / 1_000_000.0;
            }
        }
        Ok(answer)
    }
}
