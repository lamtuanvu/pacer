//! The `ops-assistant.ts` param schemas, with Zod issue text and order. Unknown
//! keys are stripped, as `z.object` does.
use super::MAX_SAFE;
use pacer_foundation::api::{Code, CoreError};
use pacer_store::assistant::{Field, LIMITS, RETENTION, SettingsChange};
use serde_json::{Map, Value, json};

const STATES: [&str; 4] = ["done", "failed", "dismissed", "stale"];
const BACKENDS: [&str; 2] = ["pacer", "executor"];

pub(crate) enum Params {
    Empty,
    Settings(SettingsChange),
    Page {
        before: Option<f64>,
        limit: Option<i64>,
    },
    Id(Option<String>),
    Fork {
        id: String,
        upto: Option<String>,
    },
    Card {
        turn_id: String,
        card_id: String,
        state: String,
        result: Option<String>,
    },
    Ask(Value),
    Tool {
        turn_id: String,
        name: String,
        params: Value,
    },
}

fn received(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

struct Issues(Vec<String>);
impl Issues {
    fn push(&mut self, path: &str, message: impl std::fmt::Display) {
        self.0.push(format!("{path}: {message}"));
    }

    /// `z.string().min(min).max(max)`, counting code points.
    fn string(
        &mut self,
        path: &str,
        value: Option<&Value>,
        min: usize,
        max: usize,
    ) -> Option<String> {
        let Some(Value::String(text)) = value else {
            self.push(
                path,
                format_args!(
                    "Invalid input: expected string, received {}",
                    received(value)
                ),
            );
            return None;
        };
        let length = text.chars().count();
        if length < min {
            self.push(
                path,
                format_args!("Too small: expected string to have >={min} characters"),
            );
        } else if length > max {
            self.push(
                path,
                format_args!("Too big: expected string to have <={max} characters"),
            );
        }
        Some(text.clone())
    }

    /// `z.number().int()` with an inclusive (or, for `positive()`, exclusive) minimum.
    fn int(
        &mut self,
        path: &str,
        value: Option<&Value>,
        min: i64,
        exclusive: bool,
        max: Option<i64>,
    ) -> Option<i64> {
        let Some(n) = value.and_then(Value::as_f64) else {
            self.push(
                path,
                format_args!(
                    "Invalid input: expected number, received {}",
                    received(value)
                ),
            );
            return None;
        };
        if n.fract() != 0.0 {
            self.push(path, "Invalid input: expected int, received number");
            return None;
        }
        if n > MAX_SAFE {
            self.push(path, "Too big: expected int to be <=9007199254740991");
        } else if n < -MAX_SAFE {
            self.push(path, "Too small: expected int to be >=-9007199254740991");
        }
        if exclusive && n <= min as f64 {
            self.push(
                path,
                format_args!("Too small: expected number to be >{min}"),
            );
        } else if !exclusive && n < min as f64 {
            self.push(
                path,
                format_args!("Too small: expected number to be >={min}"),
            );
        } else if let Some(max) = max.filter(|max| n > *max as f64) {
            self.push(path, format_args!("Too big: expected number to be <={max}"));
        }
        Some(n as i64)
    }

    /// `z.object(fields).partial().optional()`: an absent field is left alone.
    fn fields(
        &mut self,
        path: &str,
        value: Option<&Value>,
        fields: &[Field],
    ) -> Option<Vec<Option<i64>>> {
        let value = value?;
        let Some(map) = value.as_object() else {
            self.push(
                path,
                format_args!(
                    "Invalid input: expected object, received {}",
                    received(Some(value))
                ),
            );
            return None;
        };
        let parsed = fields
            .iter()
            .map(|f| match map.get(f.name) {
                None => None,
                v => self.int(&format!("{path}.{}", f.name), v, f.min, false, Some(f.max)),
            })
            .collect();
        Some(parsed)
    }

    fn nullable_string(&mut self, path: &str, value: Option<&Value>, max: usize) -> Option<String> {
        match value {
            Some(Value::Null) => None,
            v => self.string(path, v, 1, max),
        }
    }

    /// `scopeSchema`: a discriminated union on `kind`, with `days` defaulting to 7.
    fn scope(&mut self, value: Option<&Value>) -> Option<Value> {
        let Some(Value::Object(scope)) = value else {
            self.push(
                "scope",
                format_args!(
                    "Invalid input: expected object, received {}",
                    received(value)
                ),
            );
            return None;
        };
        match scope.get("kind").and_then(Value::as_str) {
            Some("dispatch") => {
                let days = match scope.get("days") {
                    None => Some(7),
                    days => self.int("scope.days", days, 1, false, Some(90)),
                };
                Some(json!({"kind": "dispatch", "days": days?}))
            }
            Some("task") => {
                let id = self.string("scope.id", scope.get("id"), 1, 128)?;
                Some(json!({"kind": "task", "id": id}))
            }
            Some("repo") => {
                let repo = self.string("scope.repo", scope.get("repo"), 1, 4096)?;
                Some(json!({"kind": "repo", "repo": repo}))
            }
            _ => {
                self.push(
                    "scope.kind",
                    "Invalid discriminator value. Expected 'dispatch' | 'task' | 'repo'",
                );
                None
            }
        }
    }

    /// `mentions: z.array(mentionSchema).max(5).optional()`. `None` is an absent field (old clients); the core reads it as none.
    fn mentions(&mut self, value: Option<&Value>) -> Option<Value> {
        let items = match value {
            None => return None,
            Some(Value::Array(items)) => items,
            v => {
                self.push(
                    "mentions",
                    format_args!("Invalid input: expected array, received {}", received(v)),
                );
                return None;
            }
        };
        let mut parsed = Vec::new();
        for (i, item) in items.iter().enumerate() {
            let path = format!("mentions.{i}");
            let Value::Object(mention) = item else {
                self.push(
                    &path,
                    format_args!(
                        "Invalid input: expected object, received {}",
                        received(Some(item))
                    ),
                );
                continue;
            };
            match mention.get("kind").and_then(Value::as_str) {
                Some(kind @ ("task" | "executor")) => {
                    if let Some(id) = self.string(&format!("{path}.id"), mention.get("id"), 1, 128)
                    {
                        parsed.push(json!({"kind": kind, "id": id}));
                    }
                }
                Some("repo") => {
                    if let Some(repo) =
                        self.string(&format!("{path}.repo"), mention.get("repo"), 1, 4096)
                    {
                        parsed.push(json!({"kind": "repo", "repo": repo}));
                    }
                }
                _ => self.push(
                    &format!("{path}.kind"),
                    "Invalid discriminator value. Expected 'task' | 'executor' | 'repo'",
                ),
            }
        }
        if items.len() > 5 {
            self.push("mentions", "Too big: expected array to have <=5 items");
        }
        Some(Value::Array(parsed))
    }

    fn finish<T>(self, value: T) -> Result<T, CoreError> {
        if self.0.is_empty() {
            Ok(value)
        } else {
            Err(CoreError::new(Code::InvalidInput, self.0.join("; ")))
        }
    }
}

/// `params ?? {}` must be an object.
fn object(params: &Value) -> Result<Map<String, Value>, CoreError> {
    match params {
        Value::Null => Ok(Map::new()),
        Value::Object(map) => Ok(map.clone()),
        other => Err(CoreError::new(
            Code::InvalidInput,
            format!(
                "params: Invalid input: expected object, received {}",
                received(Some(other))
            ),
        )),
    }
}

pub(crate) fn parse(op: &str, params: Value) -> Result<Params, CoreError> {
    let p = object(&params)?;
    let mut issues = Issues(Vec::new());
    let parsed = match op {
        "assistant.settings.set" => {
            // `z.string()….nullable().optional()`: absent keeps the stored value.
            let mut text = |name: &str, max| {
                p.get(name)
                    .map(|value| issues.nullable_string(name, Some(value), max))
            };
            let (runner, account) = (text("runner", 128), text("account", 64));
            let limits = issues.fields("limits", p.get("limits"), &LIMITS);
            let retention = issues.fields("retention", p.get("retention"), &RETENTION);
            let expect_rev = issues.int("expect_rev", p.get("expect_rev"), 0, true, None);
            // `backend: z.enum(["pacer","executor"]).optional()`: absent keeps the stored choice.
            let backend = match p.get("backend") {
                None => None,
                Some(value) => match value.as_str() {
                    Some(name) if BACKENDS.contains(&name) => Some(name.to_owned()),
                    _ => {
                        issues.push(
                            "backend",
                            "Invalid option: expected one of \"pacer\"|\"executor\"",
                        );
                        None
                    }
                },
            };
            // `model: z.string().min(1).max(100).nullable().optional()`: absent keeps it, null clears it.
            let model = match p.get("model") {
                None => None,
                value => Some(issues.nullable_string("model", value, 100)),
            };
            Params::Settings(SettingsChange {
                runner,
                account,
                model,
                limits,
                retention,
                expect_rev: expect_rev.unwrap_or(0),
                backend,
            })
        }
        "assistant.conversations" => {
            let before = match p.get("before") {
                None => None,
                Some(v) => {
                    let n = v.as_f64();
                    if n.is_none() {
                        issues.push(
                            "before",
                            format_args!(
                                "Invalid input: expected number, received {}",
                                received(Some(v))
                            ),
                        );
                    }
                    n
                }
            };
            let limit = match p.get("limit") {
                None => None,
                v => issues.int("limit", v, 1, false, Some(100)),
            };
            Params::Page { before, limit }
        }
        "assistant.selftest" => Params::Id(issues.string("account", p.get("account"), 1, 64)),
        "assistant.conversation" | "assistant.summarise" => {
            Params::Id(issues.string("id", p.get("id"), 1, 128))
        }
        "assistant.turn" | "assistant.cancel" => {
            Params::Id(issues.string("turnId", p.get("turnId"), 1, 128))
        }
        "assistant.ask" => {
            let conversation = match p.get("conversationId") {
                None => None,
                v => issues.string("conversationId", v, 1, 128),
            };
            let seed = match p.get("seedFrom") {
                None => None,
                v => issues.string("seedFrom", v, 1, 128),
            };
            let text = issues.string("text", p.get("text"), 1, 4000);
            let scope = issues.scope(p.get("scope"));
            let mentions = issues.mentions(p.get("mentions"));
            let request = issues.string("requestId", p.get("requestId"), 1, 128);
            let mut ask = json!({"text": text, "scope": scope, "requestId": request});
            if let Some(mentions) = mentions {
                ask["mentions"] = mentions;
            }
            if let Some(conversation) = conversation {
                ask["conversationId"] = Value::String(conversation);
            }
            if let Some(seed) = seed {
                ask["seedFrom"] = Value::String(seed);
            }
            Params::Ask(ask)
        }
        "assistant.delete" => Params::Id(match p.get("id") {
            None => None,
            v => issues.string("id", v, 1, 128),
        }),
        "assistant.fork" => {
            let id = issues.string("id", p.get("id"), 1, 128);
            let upto = match p.get("uptoTurnId") {
                None => None,
                v => issues.string("uptoTurnId", v, 1, 128),
            };
            Params::Fork {
                id: id.unwrap_or_default(),
                upto,
            }
        }
        "assistant.card.record" | "assistant.card.refresh" => {
            let turn_id = issues.string("turnId", p.get("turnId"), 1, 128);
            let card_id = issues.string("cardId", p.get("cardId"), 1, 128);
            let (mut state, mut result) = (None, None);
            if op == "assistant.card.record" {
                state = p
                    .get("state")
                    .and_then(Value::as_str)
                    .filter(|s| STATES.contains(s))
                    .map(str::to_owned);
                if state.is_none() {
                    issues.push("state", "Invalid option: expected one of \"done\"|\"failed\"|\"dismissed\"|\"stale\"");
                }
                if let Some(v) = p.get("result") {
                    result = issues.string("result", Some(v), 0, 500);
                }
            }
            Params::Card {
                turn_id: turn_id.unwrap_or_default(),
                card_id: card_id.unwrap_or_default(),
                state: state.unwrap_or_default(),
                result,
            }
        }
        "assistant.tool" => {
            let turn_id = issues.string("turnId", p.get("turnId"), 1, 128);
            let name = issues.string("name", p.get("name"), 1, 64);
            // `z.record(z.string(), z.unknown()).optional()`.
            let params = match p.get("params") {
                None => Value::Object(Map::new()),
                Some(value @ Value::Object(_)) => value.clone(),
                value => {
                    issues.push(
                        "params",
                        format_args!(
                            "Invalid input: expected record, received {}",
                            received(value)
                        ),
                    );
                    Value::Null
                }
            };
            Params::Tool {
                turn_id: turn_id.unwrap_or_default(),
                name: name.unwrap_or_default(),
                params,
            }
        }
        _ => Params::Empty,
    };
    issues.finish(parsed)
}
