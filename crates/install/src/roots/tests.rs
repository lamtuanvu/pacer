#![allow(clippy::unwrap_used)]
use super::*;

fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[test]
fn defaults_hang_off_home() {
    let roots = InstallRoots::resolve(&env(&[("HOME", "/h")])).unwrap();
    assert_eq!(roots.pacer_home, Path::new("/h/.pacer"));
    assert_eq!(roots.cli, Path::new("/h/.local/bin/pacer"));
    assert_eq!(roots.core, Path::new("/h/.local/bin/pacer-core"));
    assert_eq!(roots.app, Path::new("/Applications/pacer.app"));
    assert_eq!(roots.launch_agents, Path::new("/h/Library/LaunchAgents"));
    assert_eq!(roots.systemd_user, Path::new("/h/.config/systemd/user"));
    assert_eq!(
        roots.app_cli(),
        Path::new("/Applications/pacer.app/Contents/Resources/pacer")
    );
    assert_eq!(
        roots.plist("com.pacer.serve"),
        Path::new("/h/Library/LaunchAgents/com.pacer.serve.plist")
    );
    assert_eq!(roots.owner_file(), Path::new("/h/.pacer/owner.json"));
}

#[test]
fn overrides_move_each_root_independently() {
    let roots = InstallRoots::resolve(&env(&[
        ("HOME", "/t/home"),
        ("PACER_HOME", "/t/data"),
        ("PACER_INSTALL_DIR", "/t/bin"),
        ("PACER_APP_PATH", "/t/apps/pacer.app"),
    ]))
    .unwrap();
    assert_eq!(roots.pacer_home, Path::new("/t/data"));
    assert_eq!(roots.cli, Path::new("/t/bin/pacer"));
    assert_eq!(roots.core, Path::new("/t/bin/pacer-core"));
    assert_eq!(
        roots.app_cli(),
        Path::new("/t/apps/pacer.app/Contents/Resources/pacer")
    );
    assert_eq!(
        roots.launch_agents,
        Path::new("/t/home/Library/LaunchAgents")
    );
}

#[test]
fn empty_values_are_unset_and_relative_values_are_refused() {
    let roots = InstallRoots::resolve(&env(&[("HOME", "/h"), ("PACER_HOME", "")])).unwrap();
    assert_eq!(roots.pacer_home, Path::new("/h/.pacer"));
    for name in ["HOME", "PACER_HOME", "PACER_INSTALL_DIR", "PACER_APP_PATH"] {
        let error =
            InstallRoots::resolve(&env(&[("HOME", "/h"), (name, "relative/dir")])).unwrap_err();
        assert!(matches!(error, RootsError::NotAbsolute { name: n, .. } if n == name));
    }
}

#[test]
fn without_home_the_account_home_is_used_not_the_working_directory() {
    let roots = InstallRoots::resolve(&HashMap::new()).unwrap();
    assert_eq!(roots.home, crate::guard::account_home().unwrap());
}
