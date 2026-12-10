//! `captureMetadataSchema` (`src/desktop/capture-contract.ts`): what a desktop worker reports about
//! an image it took. Zod strips unknown keys and orders the output as the schema does.
use serde_json::{Map, Number, Value};

const MAX_INTEGER: f64 = 9_007_199_254_740_991.0;

/// A JSON number as JavaScript prints it: whole safe values are integers.
pub fn js_number(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() <= MAX_INTEGER {
        return Value::from(n as i64);
    }
    Number::from_f64(n).map_or(Value::Null, Value::Number)
}

fn number(value: Option<&Value>) -> Option<f64> {
    value
        .filter(|v| v.is_number())
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
}

fn safe_integer(value: Option<&Value>) -> Option<f64> {
    number(value).filter(|n| n.fract() == 0.0 && n.abs() <= MAX_INTEGER)
}

/// `z.string().min(1).max(128)` with Zod's UTF-16 length.
fn short_text(value: Option<&Value>) -> Option<&str> {
    let text = value?.as_str()?;
    let units = text.encode_utf16().count();
    (1..=128).contains(&units).then_some(text)
}

fn lower_hex(text: &str) -> bool {
    text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A parsed, validated report: `fields` is the schema-ordered object a result carries.
#[derive(Debug, Clone, PartialEq)]
pub struct Metadata {
    pub method: String,
    pub scale: f64,
    pub window_id: String,
    pub pid: f64,
    pub captured_at_ms: f64,
    pub width: Option<f64>,
    pub height: Option<f64>,
    fields: Map<String, Value>,
}

impl Metadata {
    /// `captureMetadataSchema.safeParse`: `None` for any violation.
    pub fn parse(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let method = object
            .get("method")?
            .as_str()
            .filter(|m| matches!(*m, "window" | "content"))?;
        let scale = number(object.get("scale")).filter(|n| *n > 0.0 && *n <= 8.0)?;
        let window_id = object
            .get("window_id")?
            .as_str()
            .filter(|t| (1..=20).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_digit()))?;
        let pid = safe_integer(object.get("pid")).filter(|n| *n >= 2.0)?;
        let app_version = short_text(object.get("app_version"))?;
        let app_sha256 = object
            .get("app_sha256")?
            .as_str()
            .filter(|t| t.len() == 64 && lower_hex(t))?;
        let captured = safe_integer(object.get("captured_at_ms")).filter(|n| *n >= 0.0)?;
        let viewport = |key: &str| number(object.get(key)).filter(|n| *n > 0.0 && *n <= 16384.0);
        let (viewport_width, viewport_height) =
            (viewport("viewport_width")?, viewport("viewport_height")?);
        let dimension = |key: &str| -> Option<Option<f64>> {
            match object.get(key) {
                None => Some(None),
                Some(v) => safe_integer(Some(v))
                    .filter(|n| *n > 0.0 && *n <= 16384.0)
                    .map(Some),
            }
        };
        let (width, height) = (dimension("width")?, dimension("height")?);
        let mut fields = Map::new();
        fields.insert("method".into(), Value::String(method.to_owned()));
        fields.insert("scale".into(), js_number(scale));
        fields.insert("window_id".into(), Value::String(window_id.to_owned()));
        fields.insert("pid".into(), js_number(pid));
        fields.insert("app_version".into(), Value::String(app_version.to_owned()));
        fields.insert("app_sha256".into(), Value::String(app_sha256.to_owned()));
        fields.insert("captured_at_ms".into(), js_number(captured));
        fields.insert("viewport_width".into(), js_number(viewport_width));
        fields.insert("viewport_height".into(), js_number(viewport_height));
        if let Some(w) = width {
            fields.insert("width".into(), js_number(w));
        }
        if let Some(h) = height {
            fields.insert("height".into(), js_number(h));
        }
        Some(Self {
            method: method.to_owned(),
            scale,
            window_id: window_id.to_owned(),
            pid,
            captured_at_ms: captured,
            width,
            height,
            fields,
        })
    }

    /// `{...metadata, width, height}`: the stored result with the image's real size.
    pub fn with_size(&self, width: u32, height: u32) -> Value {
        let mut fields = self.fields.clone();
        fields.insert("width".into(), Value::from(width));
        fields.insert("height".into(), Value::from(height));
        Value::Object(fields)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;

    fn good() -> Value {
        json!({"method": "window", "scale": 1, "window_id": "1", "pid": 4242,
            "app_version": "t", "app_sha256": "0".repeat(64), "captured_at_ms": 5,
            "viewport_width": 1, "viewport_height": 1, "junk": true})
    }

    #[test]
    fn unknown_keys_are_dropped_and_size_is_appended_in_schema_order() {
        let parsed = Metadata::parse(&good()).unwrap();
        let out = parsed.with_size(3, 4);
        let keys: Vec<&String> = out.as_object().unwrap().keys().collect();
        assert_eq!(keys.last().map(|k| k.as_str()), Some("height"));
        assert!(out.get("junk").is_none());
        assert_eq!(out["width"], 3);
    }

    #[test]
    fn violations_are_refused() {
        for (key, bad) in [
            ("method", json!("screen")),
            ("scale", json!(0)),
            ("scale", json!(9)),
            ("window_id", json!("abc")),
            ("pid", json!(1)),
            ("pid", json!(2.5)),
            ("app_sha256", json!("A".repeat(64))),
            ("captured_at_ms", json!(-1)),
            ("viewport_width", json!(16385)),
            ("width", json!(0)),
            ("height", Value::Null),
        ] {
            let mut value = good();
            value[key] = bad.clone();
            assert!(Metadata::parse(&value).is_none(), "{key}={bad}");
        }
        assert!(Metadata::parse(&Value::Null).is_none());
    }
}
