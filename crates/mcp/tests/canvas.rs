#![allow(clippy::unwrap_used)]
use pacer_mcp::canvas::{operation, request, shape};
use serde_json::json;
#[test]
fn every_canvas_tool_maps_to_exactly_one_operation() {
    for (tool, op) in [
        ("canvas_project_open", "canvas.project.open"),
        ("canvas_project_create", "canvas.project.create"),
        ("canvas_get", "canvas.project.get"),
        ("canvas_board_set", "canvas.board.set"),
        ("canvas_board_screenshot", "canvas.board.screenshot"),
        ("canvas_findings", "canvas.finding.list"),
        ("canvas_check_run", "canvas.check.run"),
        ("canvas_attach", "canvas.attach"),
        ("canvas_comments_list", "canvas.comment.list"),
        ("canvas_comments_wait", "canvas.comment.wait"),
        ("canvas_comment_reply", "canvas.comment.reply"),
        ("canvas_comment_addressed", "canvas.comment.setState"),
    ] {
        assert_eq!(
            request(tool, json!({"id":"project","view":"task:own"}))
                .unwrap()
                .0,
            op
        );
    }
    assert_eq!(
        operation("canvas_get", &json!({"board":"one"})),
        Some("canvas.board.get")
    );
    assert!(operation("canvas_arbitrary", &json!({})).is_none());
}
#[test]
fn optional_view_and_confirm_are_left_absent_and_screenshot_dimensions_pair() {
    assert_eq!(
        request("canvas_get", json!({"id":"p","view":"foreign"}))
            .unwrap()
            .1,
        json!({"id":"p"})
    );
    assert_eq!(
        request(
            "canvas_comments_wait",
            json!({"id":"p","lease":"l","confirm":null})
        )
        .unwrap()
        .1,
        json!({"id":"p","lease":"l"})
    );
    assert_eq!(
        request(
            "canvas_board_screenshot",
            json!({"id":"p","board":"b","view":"task:own","width":320,"height":640})
        )
        .unwrap()
        .1,
        json!({"id":"p","board":"b","view":"task:own","viewport":{"w":320,"h":640}})
    );
    assert_eq!(
        request("canvas_board_screenshot", json!({"width":1})).unwrap_err(),
        "Give width and height together."
    );
    let p = request(
        "canvas_comment_addressed",
        json!({"thread":"t","revision":"hash","expect_rev":3}),
    )
    .unwrap()
    .1;
    assert_eq!(
        p,
        json!({"thread":"t","revision":"hash","state":"addressed","expect_rev":3})
    );
}
#[test]
fn tools_strip_preview_capabilities_and_wait_identity_but_keep_attachment_lease() {
    let value = json!({"token":"private","views":[{"preview_base":"private"}],"boards":[{"preview_url":"private","hash":"hash"}],"attachment":{"lease":"lease"}});
    assert_eq!(
        shape("canvas_get", value),
        json!({"views":[{}],"boards":[{"hash":"hash"}],"attachment":{"lease":"lease"}})
    );
    assert_eq!(
        shape(
            "canvas_comments_wait",
            json!({"participant":"external:private","threads":[],"hand_over":null,"timedOut":true})
        ),
        json!({"threads":[],"hand_over":null,"timedOut":true})
    );
}
