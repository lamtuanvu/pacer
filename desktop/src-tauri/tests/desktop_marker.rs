//! Only the desktop executable carries the desktop marker, so a copy of it on PATH is
//! never mistaken for the CLI.
use pacer_desktop::packaging::DESKTOP_EXECUTABLE_MARKER;

fn carries_marker(path: &str) -> bool {
    std::fs::read(path)
        .expect("built binary")
        .windows(DESKTOP_EXECUTABLE_MARKER.len())
        .any(|window| window == DESKTOP_EXECUTABLE_MARKER)
}

#[test]
fn the_desktop_executable_carries_the_marker() {
    assert!(carries_marker(env!("CARGO_BIN_EXE_pacer")));
}
