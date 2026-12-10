//! The five `pacer-dev` workflows and their prompts, compiled in as data (origin `bundled`).
//! The prompt composition is the one the `pacer-dev` plugin used: every agent prompt gets
//! the data-marker and question rules and the real-install rule in front of its body.
use std::collections::BTreeMap;

/// The origin recorded for these definitions.
pub const ORIGIN: &str = "bundled";

const ORCHESTRATOR: &str = include_str!("../data/prompts/orchestrator.md");
const QUESTIONS: &str = include_str!("../data/prompts/questions.md");
const DATA_MARKERS: &str = include_str!("../data/prompts/data-markers.md");

const REAL_INSTALL_RULE: &str = "## Real-install rule (hard)

Never touch the person's real pacer install: `/Applications/pacer.app`, `~/.local/bin/pacer*`, `~/.pacer`, or `com.pacer.serve`. Use only a temporary `PACER_HOME`/`HOME` sandbox harness.

The one exception is this step's run evidence directory, which your task contract names (under `runs/` in pacer's data home): save the files you attach with `pacer step artifact` there. Nothing else in that data home.
";

/// One bundled definition: its id and version (read from the source), the source text and
/// the prompt files it references by path.
pub struct Bundled {
    pub id: String,
    pub version: i64,
    pub source: &'static str,
    pub prompts: BTreeMap<String, String>,
}

fn agent_prompt(body: &str) -> String {
    format!("{DATA_MARKERS}\n\n{QUESTIONS}\n\n{REAL_INSTALL_RULE}\n\n{body}")
}

fn shared() -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            "prompts/orchestrator.md".to_owned(),
            ORCHESTRATOR.to_owned(),
        ),
        ("prompts/questions.md".to_owned(), QUESTIONS.to_owned()),
        (
            "prompts/data-markers.md".to_owned(),
            DATA_MARKERS.to_owned(),
        ),
    ])
}

fn with(mut prompts: BTreeMap<String, String>, files: &[(&str, &str)]) -> BTreeMap<String, String> {
    for (path, body) in files {
        prompts.insert((*path).to_owned(), agent_prompt(body));
    }
    prompts
}

fn header(source: &str) -> (String, i64) {
    let field = |name: &str| {
        source
            .lines()
            .find_map(|l| l.strip_prefix(name))
            .map(|v| v.trim().to_owned())
    };
    (
        field("id:").unwrap_or_default(),
        field("version:").and_then(|v| v.parse().ok()).unwrap_or(0),
    )
}

/// The bundled definitions in the order the plugin listed them.
pub fn definitions() -> Vec<Bundled> {
    let brainstorm = include_str!("../data/prompts/brainstorm.md");
    let review = include_str!("../data/prompts/review.md");
    let implement = include_str!("../data/prompts/implement.md");
    let code_review = include_str!("../data/prompts/code-review.md");
    let test = include_str!("../data/prompts/test.md");
    let open_pr = include_str!("../data/prompts/open-pr.md");
    let plan = include_str!("../data/prompts/plan.md");
    let investigate = include_str!("../data/prompts/investigate.md");
    let bugfix = include_str!("../data/prompts/bugfix.md");
    let ask = include_str!("../data/prompts/ask.md");
    let table: [(&'static str, BTreeMap<String, String>); 5] = [
        (include_str!("../data/workflows/router.yaml"), shared()),
        (
            include_str!("../data/workflows/feature.yaml"),
            with(
                shared(),
                &[
                    ("prompts/brainstorm.md", brainstorm),
                    ("prompts/review.md", review),
                    ("prompts/implement.md", implement),
                    ("prompts/code-review.md", code_review),
                    ("prompts/test.md", test),
                    ("prompts/open-pr.md", open_pr),
                ],
            ),
        ),
        (
            include_str!("../data/workflows/feature-v2.yaml"),
            with(
                shared(),
                &[
                    ("prompts/brainstorm.md", brainstorm),
                    ("prompts/review.md", review),
                    ("prompts/plan.md", plan),
                    ("prompts/open-pr.md", open_pr),
                ],
            ),
        ),
        (
            include_str!("../data/workflows/bug.yaml"),
            with(
                shared(),
                &[
                    ("prompts/investigate.md", investigate),
                    ("prompts/bugfix.md", bugfix),
                    ("prompts/test.md", test),
                    ("prompts/open-pr.md", open_pr),
                ],
            ),
        ),
        (
            include_str!("../data/workflows/ask.yaml"),
            with(shared(), &[("prompts/ask.md", ask)]),
        ),
    ];
    table
        .into_iter()
        .map(|(source, prompts)| {
            let (id, version) = header(source);
            Bundled {
                id,
                version,
                source,
                prompts,
            }
        })
        .collect()
}
