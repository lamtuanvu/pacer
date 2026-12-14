#![allow(clippy::unwrap_used)]
use pacer_js_json::quoted::{self, TopLevelError};
use serde_json::json;
use std::io::Write;
use std::process::{Command, Stdio};

fn oracle(text: &str) -> Option<String> {
    let mut child = Command::new("bun")
        .args([
            "-e",
            r#"try {
const v=JSON.parse(require('fs').readFileSync(0,'utf8'));
process.stdout.write(JSON.stringify([v.jsonrpc,v.method,v.id]));
} catch { process.exit(3); }"#,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
    let result = child.wait_with_output().unwrap();
    result
        .status
        .success()
        .then(|| String::from_utf8(result.stdout).unwrap())
}

#[test]
fn top_level_matches_javascript_without_materializing_params() {
    for depth in [0, 128, 513, 10_000] {
        for leaf in [r#""\ud800""#, r#"{"\udfff":1e400}"#, "-1e400", "0"] {
            // Alternating object/array containers also exercise mismatched-close
            // rejection and escaped delimiters without a recursive test helper.
            let mut params = String::new();
            for n in 0..depth {
                params.push_str(if n % 2 == 0 {
                    "["
                } else {
                    r#"{"x":"],}","v":"#
                });
            }
            params.push_str(leaf);
            for n in (0..depth).rev() {
                params.push(if n % 2 == 0 { ']' } else { '}' });
            }
            for id in ["1", "1.5", "9007199254740992", r#""\ud800""#, "1e400"] {
                let text = format!(
                    r#"{{"method":"ignored","params":{params},"id":{id},"jsonrpc":"2.0","metho\u0064":"host.check"}}"#
                );
                let top = quoted::parse_top_level(text.as_bytes()).unwrap();
                let projected = json!([top["jsonrpc"], top["method"], top["id"]]);
                assert_eq!(quoted::stringify(&projected), oracle(&text).unwrap());
                assert!(quoted::stringify(&top).len() < 200);
            }
        }
    }
}

#[test]
fn malformed_deep_values_remain_definitively_invalid() {
    let deep = format!(
        "{}{}{}",
        "[".repeat(10_000),
        r#""\ud800""#,
        "]".repeat(10_000)
    );
    for params in [
        format!("[{deep},]"),
        format!("[{deep}}}"),
        format!(r#"{{"v":{deep},"bad":"\uZZZZ"}}"#),
        format!("[{deep},01]"),
        format!("[{deep},undefined]"),
        format!("[{deep},1e]"),
        format!("[{deep},\"\n\"]"),
    ] {
        let text = format!(r#"{{"method":"host.check","params":{params}}}"#);
        assert_eq!(
            quoted::parse_top_level(text.as_bytes()),
            Err(TopLevelError::Invalid)
        );
        assert_eq!(oracle(&text), None);
    }
}

#[test]
fn top_level_retains_types_and_last_duplicate_members() {
    let text =
        br#"{"method":"host.check","id":1,"params":[{"id":42}],"method":{},"id":[],"\ud800":0}"#;
    let top = quoted::parse_top_level(text).unwrap();
    assert!(top["method"].is_object());
    assert!(top["id"].is_array());
    assert_eq!(top["params"], json!([]));
    assert_eq!(quoted::parse_top_level(b"[1,2]"), Ok(json!(null)));
    assert_eq!(
        quoted::parse_top_level(b"{} {}"),
        Err(TopLevelError::Invalid)
    );
    let top = quoted::parse_top_level(b"{\"method\":\"host.check\",\"id\":\"\xff\"}").unwrap();
    assert_eq!(top["id"], "\u{fffd}");
}
