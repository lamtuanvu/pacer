//! The design workflow as the host pages it (`workflows.ts`): one template with two variants and, because
//! the frame has no per-branch condition and a definition cannot see a run's input, two more definitions
//! that differ only in their branch list.
use serde_json::{Map, Value, json};

const YAML: &str = include_str!("../assets/workflows/design.yaml");
/// The rules every prompt opens with, and the text about questions, are the workflow crate's own.
const MARKERS: &str = include_str!("../../workflow/data/prompts/data-markers.md");
const QUESTIONS: &str = include_str!("../../workflow/data/prompts/questions.md");
const OPEN_PR: &str = include_str!("../assets/prompts/open-pr.md");
const PROMPTS: [(&str, &str); 4] = [
    (
        "prompts/system.md",
        include_str!("../assets/prompts/system.md"),
    ),
    (
        "prompts/variant.md",
        include_str!("../assets/prompts/variant.md"),
    ),
    (
        "prompts/critique.md",
        include_str!("../assets/prompts/critique.md"),
    ),
    (
        "prompts/revise.md",
        include_str!("../assets/prompts/revise.md"),
    ),
];
/// In page order: the name, the title and the variants.
const PAGES: [(&str, &str, &str); 3] = [
    ("design", "Design", "a, b"),
    ("design-single", "Design, one variant", "a"),
    ("design-three", "Design, three variants", "a, b, c"),
];
const VERSION: u32 = 1;

fn prompts() -> Map<String, Value> {
    let mut out: Map<String, Value> = PROMPTS
        .iter()
        .map(|(path, body)| ((*path).to_owned(), json!(format!("{MARKERS}\n\n{body}"))))
        .collect();
    let open_pr = format!("{MARKERS}\n\n{QUESTIONS}\n\n{OPEN_PR}");
    out.insert("prompts/open-pr.md".into(), json!(open_pr));
    out
}

fn source(name: &str, title: &str, branches: &str) -> String {
    YAML.replacen(
        "id: pacer-design/design\n",
        &format!("id: pacer-design/{name}\n"),
        1,
    )
    .replacen("title: Design\n", &format!("title: {title}\n"), 1)
    .replacen(
        "    branches: [a, b]\n",
        &format!("    branches: [{branches}]\n"),
        1,
    )
}

/// One workflow per reply; `next` is the following page's `name@version`.
pub fn page(after: Option<&str>) -> Value {
    let key = |i: usize| PAGES.get(i).map(|(name, ..)| format!("{name}@{VERSION}"));
    let at = match after.filter(|after| !after.is_empty()) {
        None => 0,
        Some(after) => (0..PAGES.len())
            .find(|i| key(*i).as_deref() == Some(after))
            .unwrap_or(PAGES.len()),
    };
    let Some((name, title, branches)) = PAGES.get(at) else {
        return json!({"workflows": []});
    };
    let mut out = json!({"workflows": [{"name": name, "version": VERSION,
        "source": source(name, title, branches), "prompts": prompts()}]});
    if let Some(next) = key(at + 1) {
        out["next"] = json!(next);
    }
    out
}
