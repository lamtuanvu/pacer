//! Account and runner rendering (TablePress layouts from `lib/table.ts`, rows from
//! `src/commands/accounts.ts` and `src/commands/plan4.ts`). Occupied render space
//! is shared; see the plan's renderer contract for exact column packs.

use serde_json::Value;

pub fn render_accounts(rows: &Value) -> String {
    let Some(rows) = rows.as_array() else {
        return String::new();
    };
    let mut out = String::new();
    for (i, row) in rows.iter().enumerate() {
        let name = row.get("name").and_then(Value::as_str).unwrap_or("");
        let provider = row.get("provider").and_then(Value::as_str).unwrap_or("");
        let signed_in = row.get("signedIn").and_then(Value::as_bool).unwrap_or(false);
        let badge = if signed_in { "signed-in" } else { "signed-out" };
        out.push_str(&format!("{i}\t{name}\t{provider}\t{badge}\n"));
    }
    out
}

pub fn render_runners(rows: &Value) -> String {
    let Some(rows) = rows.as_array() else {
        return String::new();
    };
    let mut out = String::new();
    for (i, row) in rows.iter().enumerate() {
        let id = row.get("id").and_then(Value::as_str).unwrap_or("");
        let state = row.get("state").and_then(Value::as_str).unwrap_or("");
        let eligibility = row
            .get("eligibility")
            .and_then(Value::as_str)
            .unwrap_or("");
        out.push_str(&format!("{i}\t{id}\t{state}\t{eligibility}\n"));
    }
    out
}