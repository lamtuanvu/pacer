use super::selects_attempt_runner;

#[test]
fn a_release_build_always_selects_the_attempt_runner() {
    assert!(selects_attempt_runner(false, false));
    assert!(selects_attempt_runner(false, true));
}

#[test]
fn a_test_seams_build_selects_it_only_with_the_marker() {
    assert!(!selects_attempt_runner(true, false));
    assert!(selects_attempt_runner(true, true));
}

#[test]
fn this_build_selects_by_its_own_feature_without_a_marker() {
    // The same expression `runner_for` evaluates with no `.test-launch-real` in the home.
    assert_eq!(
        selects_attempt_runner(cfg!(feature = "test-seams"), false),
        !cfg!(feature = "test-seams")
    );
}
