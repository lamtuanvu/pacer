use pacer_lifecycle::AdmissionState;
use serde_json::{Value, json};

/// What a managed task's latest decision selected for its attempt (`selectedDispatchModel` and
/// `selectedDispatchTier`, `src/dispatch/runtime.ts`, read by `runner.ts` `:719` and `:748`).
pub struct Selected {
    /// The candidate's exact model, or none to leave the executor's default.
    pub model: Option<String>,
    /// The tier explanation, with the difficulty the task asked for.
    pub tier: Option<Value>,
}

/// `None` unless the task's latest decision ranked a candidate.
pub fn selected(home: &std::path::Path, task: &Value) -> Option<Selected> {
    let id = task["id"].as_str()?;
    let mut state = AdmissionState::open(home).ok()?;
    let work = state.work(id).ok()??;
    let data: String = state
        .tasks
        .connection()
        .ok()?
        .query_row(
            "SELECT data FROM work_decisions WHERE task_id=? ORDER BY attempt DESC LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .ok()?;
    let preview: Value = serde_json::from_str(&data).ok()?;
    if preview["proposal"]["state"] != "ranked" {
        return None;
    }
    let wanted = match &preview["selectedCandidateId"] {
        Value::Null => &preview["proposal"]["choices"][0]["id"],
        chosen => chosen,
    };
    let candidate = preview["request"]["candidates"]
        .as_array()?
        .iter()
        .find(|c| &c["id"] == wanted);
    let binding = candidate.map(|c| &c["binding"]);
    let model = binding
        .filter(|b| b["kind"] == "exact")
        .and_then(|b| b["id"].as_str().map(str::to_owned));
    let tier = preview["proposal"]["tier"].as_object().map(|tier| {
        let mut tier = Value::Object(tier.clone());
        let source = task["difficultySource"].as_str();
        tier["requestedDifficulty"] = match source {
            Some("unspecified") => json!("unspecified"),
            _ => json!(task["difficulty"].as_str().unwrap_or("unspecified")),
        };
        tier["difficultySource"] = json!(match source {
            Some("brief") => "explicit",
            Some("unspecified") => "unspecified",
            _ => "legacy",
        });
        tier["effectiveDifficulty"] = task["difficulty"]
            .as_str()
            .or_else(|| work["options"]["difficulty"].as_str())
            .map_or(json!("standard"), |d| json!(d));
        tier
    });
    Some(Selected { model, tier })
}
