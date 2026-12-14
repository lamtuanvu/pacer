//! OS-enforced, deny-by-default filesystem boundary for the S2.9 child scenario.
//! No caller-supplied command: only this test executable and its fixed filtered test run.
use std::{path::Path, process::Command};

pub fn child(home: &Path, executable: &Path) -> Command {
    #[cfg(target_os = "macos")]
    let mut command = {
        // Descriptor walks open each ancestor directory. Allow only those exact directories,
        // never their sibling files or descendants. Outside-file negative controls stay denied.
        let ancestors = home
            .ancestors()
            .skip(1)
            .map(|path| format!("(literal {})", quote(path)))
            .collect::<Vec<_>>()
            .join(" ");
        let profile = format!(
            r#"(version 1)
(deny default)
(allow process* sysctl-read mach-lookup signal)
(allow file-read-metadata)
(allow file-read* file-write* (subpath {home}))
(allow file-read* {ancestors} (literal {exe}) (subpath "/usr/lib")
 (literal "/dev/null") (literal "/dev/urandom"))
"#,
            ancestors = ancestors,
            home = quote(home),
            exe = quote(executable)
        );
        let mut cmd = Command::new("/usr/bin/sandbox-exec");
        cmd.args(["-p", &profile]).arg(executable);
        cmd
    };
    #[cfg(target_os = "linux")]
    let mut command = {
        // Bubblewrap supplies mount and network namespaces. Only runtime library trees and
        // the test executable are mounted read-only; the fixture home is the sole write mount.
        // Missing bwrap or unavailable namespaces fails the gate rather than running unguarded.
        let mut cmd = Command::new("bwrap");
        cmd.args([
            "--die-with-parent",
            "--unshare-all",
            "--new-session",
            "--tmpfs",
            "/",
        ]);
        for root in ["/lib", "/lib64", "/usr/lib", "/usr/lib64"] {
            if Path::new(root).exists() {
                cmd.args(["--ro-bind", root, root]);
            }
        }
        cmd.args(["--dev", "/dev", "--proc", "/proc"])
            .arg("--ro-bind")
            .arg(executable)
            .arg(executable)
            .arg("--bind")
            .arg(home)
            .arg(home)
            .arg("--chdir")
            .arg(home)
            .arg(executable);
        cmd
    };
    command
        .args(["--exact", "filesystem_guard_child", "--nocapture"])
        .env_clear()
        .env("HOME", home)
        .env("PACER_HOME", home.join("pacer"))
        .env("PACER_LOGIN_ENV", "off")
        .env("PACER_S29_GUARD_HOME", home)
        .current_dir(home);
    command
}

#[cfg(target_os = "macos")]
fn quote(path: &Path) -> String {
    serde_json::to_string(&path.to_string_lossy()).unwrap()
}
