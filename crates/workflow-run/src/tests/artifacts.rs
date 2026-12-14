#![allow(clippy::unwrap_used)]
use super::*;
#[test]
fn cap_is_enforced_by_read_loop_and_wouldblock_is_refused() {
    let mut out = vec![];
    assert_eq!(
        copy_capped(&mut &b"abcd"[..], &mut out, 3)
            .unwrap_err()
            .code,
        Code::TooLarge
    );
    assert!(out.is_empty());
    struct Block;
    impl Read for Block {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::WouldBlock.into())
        }
    }
    assert_eq!(
        copy_capped(&mut Block, &mut out, FILE_LIMIT)
            .unwrap_err()
            .code,
        Code::NotAllowed
    );
}
#[test]
fn evidence_hash_and_orphan_cleanup_use_clock_and_writer_liveness() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        tmp.path().to_path_buf(),
        tmp.path().to_path_buf(),
        Default::default(),
        0.0,
    );
    let dir = evidence_dir(&ctx, "run_aaaaaaaaaa", "request").unwrap();
    assert_eq!(dir.file_name().unwrap(), "1f58b9145b24d108");
    let name = format!("art_aaaaaaaaaa.tmp-{}-ab", std::process::id());
    let live = dir.join(name);
    let dead = dir.join("art_aaaaaaaaaa.tmp-2147483647-ab");
    fs::write(&live, "").unwrap();
    fs::write(&dead, "").unwrap();
    fs::write(dir.join("untouched"), "").unwrap();
    clean_orphan_tmp(&dir, 0.0);
    assert!(live.exists());
    assert!(!dead.exists());
    clean_orphan_tmp(&dir, f64::MAX);
    assert!(!live.exists());
    assert!(dir.join("untouched").exists());
}
