//! The run operations' parameter checks with Zod's issue text (`op-schemas/workflow.ts`):
//! every issue at once, joined by `; `, before any effect.
use pacer_foundation::api::{Code, CoreError};
use serde_json::{Map, Value};

pub const RUN_ID_PATTERN: &str = "/^run_[a-z2-7]{10}$/";
const PRIORITIES: [&str; 3] = ["urgent", "normal", "background"];
const STATUSES: [&str; 5] = ["running", "waiting", "done", "failed", "stopped"];

#[derive(Clone, Copy)]
pub enum Field {
    Str(usize, usize),
    RunId,
    Enum(&'static [&'static str]),
    Draft,
    PositiveInt,
    Record,
    Bool,
    Steps,
    Note,
    Source,
    Summary,
}

pub const PRIORITY: Field = Field::Enum(&PRIORITIES);
pub const STATUS: Field = Field::Enum(&STATUSES);

/// `(name, field, required)`.
pub type Shape = &'static [(&'static str, Field, bool)];

pub const START: Shape = &[
    ("workflow", Field::Str(1, 256), true),
    ("repo", Field::Str(1, 4096), true),
    ("brief", Field::Str(1, 8000), true),
    ("title", Field::Str(1, 120), false),
    ("priority", PRIORITY, false),
    ("publish", Field::Draft, false),
];
pub const GET: Shape = &[("id", Field::RunId, true)];
pub const LIST: Shape = &[("status", STATUS, false)];
pub const ANSWER: Shape = &[
    ("id", Field::RunId, true),
    ("step", Field::Str(1, 128), true),
    ("answer", Field::Str(1, 4000), true),
    ("note", Field::Note, false),
    ("expect_rev", Field::PositiveInt, true),
];
pub const STOP: Shape = &[
    ("id", Field::RunId, true),
    ("expect_rev", Field::PositiveInt, true),
];
pub const SET_PRIORITY: Shape = &[
    ("id", Field::RunId, true),
    ("priority", PRIORITY, true),
    ("expect_rev", Field::PositiveInt, true),
];
pub const SET_PLANNER: Shape = &[
    ("id", Field::RunId, true),
    ("planner", Field::Str(1, 64), true),
    ("expect_rev", Field::PositiveInt, true),
];
pub const SET_AUTO: Shape = &[
    ("id", Field::RunId, true),
    ("auto", Field::Bool, false),
    ("strict_steps", Field::Steps, false),
    ("expect_rev", Field::PositiveInt, true),
];
pub const SUMMARY: Shape = &[
    ("id", Field::RunId, true),
    ("kind", Field::Enum(&["summary"]), true),
    ("summary", Field::Str(1, usize::MAX), true),
    ("reason", Field::Str(1, 4000), false),
];
pub const SET_BUDGET: Shape = &[
    ("id", Field::RunId, true),
    ("orchestrator_turns", Field::PositiveInt, false),
    ("message_turns", Field::PositiveInt, false),
    ("expect_rev", Field::PositiveInt, true),
];
pub const RESULT: Shape = &[("result", Field::Record, true)];
pub const SKIP_RETRY: Shape = &[
    ("id", Field::RunId, true),
    ("step", Field::Str(1, 128), true),
    ("branch", Field::Str(1, 128), false),
    ("expect_rev", Field::PositiveInt, false),
];

pub const CHOOSE: Shape = &[
    ("id", Field::RunId, true),
    ("step", Field::Str(1, 128), true),
    ("workflow", Field::Str(1, 256), true),
    ("reason", Field::Str(1, 4000), true),
];

pub fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn run_id(text: &str) -> bool {
    text.len() == 14
        && text.starts_with("run_")
        && text[4..]
            .bytes()
            .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
}

fn expected(name: &str, kind: &str, value: Option<&Value>) -> String {
    format!(
        "{name}: Invalid input: expected {kind}, received {}",
        value.map_or("undefined", type_name)
    )
}

fn issues(name: &str, field: Field, value: Option<&Value>, out: &mut Vec<String>) {
    match field {
        Field::Str(min, max) => match value {
            Some(Value::String(s)) => {
                let len = s.encode_utf16().count();
                if len < min {
                    out.push(format!(
                        "{name}: Too small: expected string to have >={min} characters"
                    ));
                } else if len > max {
                    out.push(format!(
                        "{name}: Too big: expected string to have <={max} characters"
                    ));
                }
            }
            other => out.push(expected(name, "string", other)),
        },
        Field::Source => match value {
            Some(Value::String(_)) => issues(name, Field::Str(1, 256 * 1024), value, out),
            Some(v @ Value::Object(_)) => {
                let bytes =
                    pacer_workflow::definition_json(&pacer_config::yaml_value::Value::from(v))
                        .len();
                if bytes > 256 * 1024 {
                    out.push(format!(
                        "{name}: object-form source is {bytes} bytes; max is 262144"
                    ));
                }
            }
            _ => out.push(format!("{name}: Invalid input")),
        },
        Field::Summary => {
            issues(name, Field::Str(1, usize::MAX), value, out);
            if value
                .and_then(Value::as_str)
                .is_some_and(|s| s.len() > 4096)
            {
                out.push(format!("{name}: Summary exceeds 4096 bytes UTF-8"));
            }
        }
        Field::RunId => match value {
            Some(Value::String(s)) if run_id(s) => {}
            Some(Value::String(_)) => out.push(format!(
                "{name}: Invalid string: must match pattern {RUN_ID_PATTERN}"
            )),
            other => out.push(expected(name, "string", other)),
        },
        Field::Enum(options) => match value {
            Some(Value::String(s)) if options.contains(&s.as_str()) => {}
            _ => out.push(format!(
                "{name}: Invalid option: expected one of {}",
                options
                    .iter()
                    .map(|o| format!("\"{o}\""))
                    .collect::<Vec<_>>()
                    .join("|")
            )),
        },
        Field::Draft => {
            if value != Some(&Value::String("draft".into())) {
                out.push(format!("{name}: Invalid input: expected \"draft\""));
            }
        }
        Field::PositiveInt => match value {
            Some(Value::Number(n)) => {
                let f = n.as_f64().unwrap_or(0.0);
                if f.fract() != 0.0 || !f.is_finite() {
                    out.push(format!(
                        "{name}: Invalid input: expected int, received number"
                    ));
                } else if f <= 0.0 {
                    out.push(format!("{name}: Too small: expected number to be >0"));
                }
            }
            other => out.push(expected(name, "number", other)),
        },
        Field::Record => match value {
            Some(Value::Object(_)) => {}
            other => out.push(expected(name, "record", other)),
        },
        Field::Bool => {
            if !value.is_some_and(Value::is_boolean) {
                out.push(expected(name, "boolean", value));
            }
        }
        Field::Steps => match value {
            Some(Value::Array(items)) => {
                for (i, item) in items.iter().enumerate() {
                    issues(&format!("{name}.{i}"), Field::Str(1, 128), Some(item), out);
                }
            }
            other => out.push(expected(name, "array", other)),
        },
        Field::Note => match value {
            Some(Value::String(s)) if s.encode_utf16().count() > 4000 => {
                out.push(format!("{name}: note must be at most 4000 characters"));
            }
            Some(Value::String(_)) => {}
            other => out.push(expected(name, "string", other)),
        },
    }
}

/// The checked object: unknown keys stripped, as Zod's object schema does.
pub fn check(shape: Shape, params: &Value) -> Result<Map<String, Value>, CoreError> {
    let empty = Map::new();
    let object = match params {
        Value::Object(map) => map,
        Value::Null => &empty,
        other => {
            return Err(CoreError::new(
                Code::InvalidInput,
                format!(
                    "params: Invalid input: expected object, received {}",
                    type_name(other)
                ),
            ));
        }
    };
    let mut found = vec![];
    let mut out = Map::new();
    for &(name, field, required) in shape {
        let value = object.get(name);
        if value.is_none() && !required {
            continue;
        }
        issues(name, field, value, &mut found);
        if let Some(v) = value {
            out.insert(name.to_owned(), v.clone());
        }
    }
    if found.is_empty() {
        Ok(out)
    } else {
        Err(CoreError::new(Code::InvalidInput, found.join("; ")))
    }
}

pub fn text<'a>(p: &'a Map<String, Value>, name: &str) -> Option<&'a str> {
    p.get(name).and_then(Value::as_str)
}

pub fn int(p: &Map<String, Value>, name: &str) -> Option<i64> {
    p.get(name).and_then(Value::as_f64).map(|f| f as i64)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn issues_read_as_zod_writes_them() {
        let e = check(GET, &json!({"id": "nope"})).unwrap_err();
        assert_eq!(
            e.message,
            "id: Invalid string: must match pattern /^run_[a-z2-7]{10}$/"
        );
        let e = check(STOP, &json!({})).unwrap_err();
        assert_eq!(
            e.message,
            "id: Invalid input: expected string, received undefined; expect_rev: Invalid input: expected number, received undefined"
        );
        let e = check(STOP, &json!({"id": "run_abcdefgh23", "expect_rev": 0})).unwrap_err();
        assert_eq!(e.message, "expect_rev: Too small: expected number to be >0");
        let e = check(
            START,
            &json!({"workflow": "w", "repo": "/r", "brief": "", "priority": "x"}),
        )
        .unwrap_err();
        assert_eq!(
            e.message,
            "brief: Too small: expected string to have >=1 characters; priority: Invalid option: expected one of \"urgent\"|\"normal\"|\"background\""
        );
        let e = check(RESULT, &json!({"result": [1]})).unwrap_err();
        assert_eq!(
            e.message,
            "result: Invalid input: expected record, received array"
        );
        let ok = check(LIST, &json!({"status": "done", "extra": 1})).unwrap();
        assert_eq!(ok.len(), 1);
    }
}
