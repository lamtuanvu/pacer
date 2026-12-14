#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
#[test]
fn isolated_files_refuse_symlinks_and_directories_are_private() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("run");
    private_dir(&dir).unwrap();
    assert_eq!(
        fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let outside = tmp.path().join("outside");
    fs::write(&outside, "keep").unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("system.txt")).unwrap();
    assert!(private_file(&dir.join("system.txt"), "replace").is_err());
    assert_eq!(fs::read_to_string(outside).unwrap(), "keep");
    std::os::unix::fs::symlink(&dir, tmp.path().join("linked")).unwrap();
    assert!(private_dir(&tmp.path().join("linked")).is_err());
    private_file(&dir.join("AGENTS.md"), "").unwrap();
    assert_eq!(
        fs::metadata(dir.join("AGENTS.md"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}
#[test]
fn transcript_caps_do_not_split_characters_or_forward_invalid_claude_handles() {
    let text = seeded(
        &[
            (Role::User, "x".repeat(300000)),
            (Role::Assistant, "kept".into()),
        ],
        "question",
    );
    assert!(text.contains("Assistant: kept"));
    assert!(!text.contains(&"x".repeat(100)));
    let text = seeded(&[], &"界".repeat(100000));
    assert!(text.len() <= 262144);
    assert!(text.ends_with('界'));
    assert!(!valid_claude_session("--resume=bad"));
    assert!(!valid_claude_session(
        "00000000-0000-4000-8000-00000000000A"
    ));
    assert!(valid_claude_session("00000000-0000-4000-8000-00000000000a"));
}
