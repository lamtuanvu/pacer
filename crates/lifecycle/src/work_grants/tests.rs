use super::*;

#[test]
fn tokens_are_well_formed_and_hash_stably() {
    let t = token("pwg_");
    assert!(well_formed(&t, "pwg_"));
    assert!(!well_formed(&t, "pet_"));
    assert_eq!(token_hash(&t), token_hash(&t));
    assert_ne!(token("pwg_"), t);
    assert!(!well_formed("pwg_xyz", "pwg_"));
}
