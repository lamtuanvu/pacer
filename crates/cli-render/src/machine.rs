//! Machine identity text (`src/commands/machine.ts:10-15`).

use serde_json::Value;

const COPIED: &str = "This home looks copied from another machine. Run pacer machine rotate --yes to give it its own identity.";

fn field(value: &Value, key: &str) -> String {
    match value.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

pub fn format(value: &Value) -> String {
    if value.get("newId").is_some() {
        return format!(
            "Machine key rotated.\nold id  {}\nnew id  {}",
            field(value, "oldId"),
            field(value, "newId")
        );
    }
    let mut lines = vec![
        format!("name  {}", field(value, "name")),
        format!("id    {}", field(value, "id")),
        format!("rev   {}", field(value, "rev")),
    ];
    if value.get("cloneSuspected").and_then(Value::as_bool) == Some(true) {
        lines.push(COPIED.into());
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn formats_view_and_rotation() {
        let view = json!({"id": "m1", "name": "box", "rev": 3, "cloneSuspected": false});
        assert_eq!(format(&view), "name  box\nid    m1\nrev   3");
        let rotated = json!({"oldId": "m1", "newId": "m2"});
        assert_eq!(
            format(&rotated),
            "Machine key rotated.\nold id  m1\nnew id  m2"
        );
    }
}
