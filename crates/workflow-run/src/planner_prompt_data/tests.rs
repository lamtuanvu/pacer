#![allow(clippy::unwrap_used)]
use super::*;
use pacer_foundation::Ctx;
use pacer_workflow::template::{data_preamble, step_result_instruction};

const NONCE: &str = "0123456789abcdef";
const HEADER: &str = "## Orchestrator step root/work#1\nThis block is the step to perform. End with `pacer step result --json '<object>'`.";

fn block(template: &str, brief: &str) -> String {
    let temp = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        temp.path().into(),
        temp.path().join("pacer"),
        Default::default(),
        100.0,
    );
    let conn = db::open(&ctx).unwrap();
    let def = json!({"id":"test","version":1,"entry":"work","steps":{"work":{"type":"agent","role":"orchestrator","prompt":template}},"edges":[]});
    conn.execute(
        "INSERT INTO workflow_defs(id,version,source,def,added_at) VALUES ('test',1,'',?,1)",
        [def.to_string()],
    )
    .unwrap();
    conn.execute("INSERT INTO workflow_runs(id,workflow,version,repo,brief,title,status,loops,rev,created_at,updated_at) VALUES ('root','test',1,'repo',?,'title','running','{}',1,1,1)", [brief]).unwrap();
    conn.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,status,started_at) VALUES ('root','work',1,'','running',1)", []).unwrap();
    let root = db::require_run(&conn, "root").unwrap();
    open_blocks(&conn, &root, &tree_steps(&conn, "root").unwrap(), NONCE)
        .unwrap()
        .remove(0)
}

#[test]
fn template_above_six_kib_keeps_its_final_requirement() {
    let template = format!("{}\nFINAL REQUIREMENT", "x".repeat(6656));
    let rendered = block(&template, "brief");
    assert!(rendered.contains(&template));
    assert!(rendered.len() <= 8192);
}

#[test]
fn short_template_keeps_a_two_kib_substitution() {
    let brief = "b".repeat(2048);
    let rendered = block("Perform {{brief}}", &brief);
    assert!(rendered.contains(&brief));
    assert!(!rendered.contains("…[truncated]"));
}

#[test]
fn oversized_substitution_uses_ts_remaining_budget_and_halving() {
    // TS: header=115 bytes, body budget=7565; rendering 7565 exceeds
    // 8192 with fences/preamble/instruction, so halve once to 3782.
    assert_eq!(HEADER.len(), 115);
    let expected_body = format!(
        "--- data {NONCE} from the brief ---\n{}…[truncated]\n--- end data {NONCE} ---",
        "b".repeat(3782 - "…[truncated]".len())
    );
    let expected = format!(
        "{HEADER}\n{}\n\nPerform {expected_body}\n\n{}",
        data_preamble(NONCE),
        step_result_instruction("root", "work")
    );
    assert_eq!(block("Perform {{brief}}", &"b".repeat(16384)), expected);
}

#[test]
fn oversized_template_uses_ts_last_resort_body_cut() {
    let instruction = step_result_instruction("root", "work");
    let budget = 8192 - HEADER.len() - instruction.len() - 256;
    let prefix = format!("{}\n\n", data_preamble(NONCE));
    let expected = format!(
        "{HEADER}\n{prefix}{}…[truncated]\n\n{instruction}",
        "x".repeat(budget - prefix.len() - "…[truncated]".len())
    );
    assert_eq!(block(&"x".repeat(10000), "brief"), expected);
}
