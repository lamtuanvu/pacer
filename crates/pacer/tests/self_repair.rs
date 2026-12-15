#![allow(clippy::unwrap_used)]
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Output},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

#[test]
fn explicit_core_repair_refuses_a_desktop_bundle_without_mutation() {
    bundled_repair_refusal("self-repair");
}
#[test]
fn automatic_core_repair_refuses_a_desktop_bundle_without_mutation() {
    bundled_repair_refusal("dashboard");
}
fn bundled_repair_refusal(command: &str) {
    let install = Install::new();
    let resources = install.dir.path().join("pacer.app/Contents/Resources");
    fs::create_dir_all(&resources).unwrap();
    let bundled = resources.join("pacer");
    fs::copy(&install.exe, &bundled).unwrap();
    let script = install.script();
    let feed = Feed::new(&install.version, &script, &hash(&script));
    let output = Command::new(&bundled)
        .arg(command)
        .env_remove("PACER_CORE_ARGV")
        .env_remove("PACER_BIN")
        .env("PACER_HOME", install.dir.path().join("state"))
        .env("PACER_NO_SELF_REPAIR", "0")
        .env("PACER_RELEASE_BASE", &feed.base)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("complete desktop app"));
    assert_eq!(feed.requests.load(Ordering::SeqCst), 0);
    let files: Vec<_> = fs::read_dir(&resources)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(files, vec![std::ffi::OsString::from("pacer")]);
}

#[test]
fn version_probes_do_not_inherit_runtime_preload_options() {
    let install = Install::new();
    let marker = install.dir.path().join("preload-ran");
    fs::write(install.core(), format!("#!/bin/sh\nif [ \"$1\" = --version ]; then\n  if [ -n \"$BUN_OPTIONS$NODE_OPTIONS\" ]; then echo executed > \"$PACER_TEST_PRELOAD_MARKER\"; fi\n  echo 'pacer {}'\nelse echo repaired-route; fi\n", install.version)).unwrap();
    fs::set_permissions(install.core(), fs::Permissions::from_mode(0o755)).unwrap();
    let output = Command::new(&install.exe)
        .arg("dashboard")
        .env_remove("PACER_CORE_ARGV")
        .env("PACER_NO_SELF_REPAIR", "0")
        .env("PACER_HOME", install.dir.path().join("state"))
        .env("PACER_TEST_PRELOAD_MARKER", &marker)
        .env("BUN_OPTIONS", "injected-bun-preload")
        .env("NODE_OPTIONS", "injected-node-preload")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "repaired-route\n");
    assert!(
        !marker.exists(),
        "ambient preload options reached the version probe"
    );
}

#[test]
fn version_probe_bounds_time_and_output() {
    let dir = tempfile::tempdir().unwrap();
    let core = dir.path().join("core");
    for script in [
        "#!/bin/sh\nprintf '%0100000d' 0\n",
        "#!/bin/sh\necho 'pacer 1.2.3 extra'\n",
        "#!/bin/sh\nexec sleep 30\n",
    ] {
        fs::write(&core, script).unwrap();
        fs::set_permissions(&core, fs::Permissions::from_mode(0o755)).unwrap();
        let started = std::time::Instant::now();
        assert_eq!(pacer_cli::self_repair::core_version(&core), None);
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}

#[test]
fn insecure_or_credentialed_release_bases_are_rejected_locally() {
    for base in [
        "http://example.invalid",
        "https://user:pass@example.invalid",
        "http://127.0.0.1:1/?query",
        "file:///tmp",
    ] {
        let install = Install::new();
        let output = install.run(&["self-repair", "--base", base], base, false);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("invalid release"));
        assert!(!install.core().exists());
    }
}

struct Feed {
    base: String,
    stop: Arc<AtomicBool>,
    requests: Arc<AtomicUsize>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Feed {
    fn new(version: &str, core: &[u8], hash: &str) -> Self {
        Self::altered(version, core, hash, None, |_| {}, None)
    }
    fn with_assistant(
        version: &str,
        core: &[u8],
        hash: &str,
        assistant: &[u8],
        assistant_hash: &str,
    ) -> Self {
        Self::altered(
            version,
            core,
            hash,
            Some((assistant, assistant_hash)),
            |_| {},
            None,
        )
    }
    fn altered(
        version: &str,
        core: &[u8],
        hash: &str,
        assistant: Option<(&[u8], &str)>,
        alter: impl FnOnce(&mut serde_json::Value),
        sums_override: Option<String>,
    ) -> Self {
        let os = if cfg!(target_os = "macos") {
            "darwin"
        } else {
            "linux"
        };
        let arch = if cfg!(target_arch = "aarch64") {
            "arm64"
        } else {
            "x64"
        };
        let file = format!("pacer-core-{os}-{arch}");
        let assistant_file = format!("pacer-assistant-pacer-{os}-{arch}");
        let mut manifest = serde_json::json!({"version":version,"assets":[{
            "os":os,"arch":arch,"file":format!("pacer-{os}-{arch}"),
            "sha256":"0".repeat(64),"size":1,
            "companions":[{"name":"pacer-core","file":file,"sha256":hash,"size":core.len()}]
        }]});
        if let Some((bytes, assistant_hash)) = assistant {
            manifest["assets"][0]["nativePlugins"] = serde_json::json!([{
                "name":"pacer-assistant-pacer",
                "file":assistant_file,
                "sha256":assistant_hash,
                "size":bytes.len()
            }]);
        }
        alter(&mut manifest);
        let manifest = manifest.to_string();
        let sums_body = sums_override.unwrap_or_else(|| {
            let mut body = format!("{hash}  {file}\n");
            if let Some((_, assistant_hash)) = assistant {
                body.push_str(&format!("{assistant_hash}  {assistant_file}\n"));
            }
            body
        });
        let mut routes = HashMap::from([
            (format!("/{version}/manifest.json"), manifest.into_bytes()),
            (format!("/{version}/SHA256SUMS"), sums_body.into_bytes()),
            (format!("/{version}/{file}"), core.to_vec()),
        ]);
        if let Some((bytes, _)) = assistant {
            routes.insert(format!("/{version}/{assistant_file}"), bytes.to_vec());
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(AtomicUsize::new(0));
        let halt = stop.clone();
        let count = requests.clone();
        let worker = thread::spawn(move || {
            while !halt.load(Ordering::Relaxed) {
                if let Ok((mut stream, _)) = listener.accept() {
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(1)))
                        .unwrap();
                    let mut request = String::new();
                    let mut reader = BufReader::new(&stream);
                    if reader.read_line(&mut request).unwrap_or_default() == 0 {
                        continue;
                    }
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or_default() == 0 || line == "\r\n" {
                            break;
                        }
                    }
                    let path = request.split_whitespace().nth(1).unwrap_or_default();
                    count.fetch_add(1, Ordering::Relaxed);
                    let (status, bytes) = routes
                        .get(path)
                        .map(|b| (200, b.as_slice()))
                        .unwrap_or((404, b"missing"));
                    let header = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bytes.len()
                    );
                    let _ = stream
                        .write_all(header.as_bytes())
                        .and_then(|()| stream.write_all(bytes));
                } else {
                    thread::sleep(Duration::from_millis(5));
                }
            }
        });
        Self {
            base,
            stop,
            requests,
            worker: Some(worker),
        }
    }
}
impl Drop for Feed {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            worker.join().unwrap();
        }
    }
}

#[test]
fn invalid_manifest_identity_and_sizes_never_download_the_core() {
    for case in ["version", "duplicate", "name", "file", "oversize", "zero"] {
        let install = Install::new();
        let script = install.script();
        let feed = Feed::altered(
            &install.version,
            &script,
            &hash(&script),
            None,
            |v| match case {
                "version" => v["version"] = "0.0.1".into(),
                "duplicate" => {
                    let asset = v["assets"][0].clone();
                    v["assets"].as_array_mut().unwrap().push(asset);
                }
                "name" => v["assets"][0]["companions"][0]["name"] = "unknown".into(),
                "file" => v["assets"][0]["companions"][0]["file"] = "../pacer".into(),
                "oversize" => v["assets"][0]["companions"][0]["size"] = (201 * 1024 * 1024).into(),
                _ => v["assets"][0]["companions"][0]["size"] = 0.into(),
            },
            None,
        );
        let output = install.run(&["self-repair"], &feed.base, false);
        assert!(!output.status.success(), "{case}");
        assert!(!install.core().exists());
        assert_eq!(feed.requests.load(Ordering::Relaxed), 1);
    }
}

#[path = "support/copied_front.rs"]
mod copied_front;

struct Install {
    dir: tempfile::TempDir,
    exe: PathBuf,
    version: String,
}
impl Install {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("pacer");
        fs::copy(env!("CARGO_BIN_EXE_pacer"), &exe).unwrap();
        let output = copied_front::copied_front_version(&exe).unwrap();
        let version = String::from_utf8(output.stdout)
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .to_owned();
        Self { dir, exe, version }
    }
    fn run(&self, args: &[&str], base: &str, disabled: bool) -> Output {
        Command::new(&self.exe)
            .args(args)
            .env_remove("PACER_CORE_ARGV")
            .env_remove("PACER_BIN")
            .env("PACER_HOME", self.dir.path().join("state"))
            .env("PACER_RELEASE_BASE", base)
            .env("PACER_NO_SELF_REPAIR", if disabled { "1" } else { "0" })
            .output()
            .unwrap()
    }
    fn core(&self) -> PathBuf {
        self.dir.path().join("pacer-core")
    }
    fn script(&self) -> Vec<u8> {
        format!("#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'pacer {}'; else echo repaired-route; fi\n", self.version).into_bytes()
    }
}

// openssl is only a test fixture helper; production hashing is in Rust.
fn hash(bytes: &[u8]) -> String {
    let mut child = Command::new("openssl")
        .args(["dgst", "-sha256"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(bytes).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout)
        .unwrap()
        .split_whitespace()
        .last()
        .unwrap()
        .into()
}

#[test]
fn automatic_repair_downloads_own_version_and_executes_core() {
    let install = Install::new();
    let script = install.script();
    let feed = Feed::new(&install.version, &script, &hash(&script));
    let output = install.run(&["dashboard"], &feed.base, false);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "repaired-route\n");
    assert_eq!(fs::read(install.core()).unwrap(), script);
    assert_eq!(
        fs::metadata(install.core()).unwrap().permissions().mode() & 0o777,
        0o755
    );
    let again = install.run(&["dashboard"], &feed.base, false);
    assert!(again.status.success());
    // First repair: manifest + SHA256SUMS + core.
    assert_eq!(feed.requests.load(Ordering::Relaxed), 3);
    let cache = install.dir.path().join("state/run/core-version.json");
    assert_eq!(
        fs::metadata(cache).unwrap().permissions().mode() & 0o777,
        0o600
    );
    // Replacing the file must invalidate the successful hourly cache immediately.
    fs::write(install.core(), "#!/bin/sh\necho 'pacer 0.0.1'\n").unwrap();
    let replaced = install.run(&["dashboard"], &feed.base, false);
    assert!(replaced.status.success());
    assert_eq!(fs::read(install.core()).unwrap(), script);
    assert_eq!(feed.requests.load(Ordering::Relaxed), 6);
}

#[test]
fn explicit_repair_replaces_wrong_version_and_is_idempotent() {
    let install = Install::new();
    fs::write(install.core(), "#!/bin/sh\necho 'pacer 0.0.1'\n").unwrap();
    fs::set_permissions(install.core(), fs::Permissions::from_mode(0o755)).unwrap();
    let script = install.script();
    let feed = Feed::new(&install.version, &script, &hash(&script));
    for _ in 0..2 {
        let output = install.run(&["self-repair", "--base", &feed.base], &feed.base, false);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert_eq!(fs::read(install.core()).unwrap(), script);
    // First call: manifest + SHA256SUMS + core. Second call re-reads the manifest when the
    // optional assistant sibling is absent (ADR 0031: may still need to install it).
    assert_eq!(feed.requests.load(Ordering::Relaxed), 4);
}

#[test]
fn explicit_repair_restores_missing_assistant_when_manifest_lists_it() {
    let install = Install::new();
    let script = install.script();
    let feed = Feed::with_assistant(
        &install.version,
        &script,
        &hash(&script),
        &script,
        &hash(&script),
    );
    fs::write(install.core(), &script).unwrap();
    fs::set_permissions(install.core(), fs::Permissions::from_mode(0o755)).unwrap();
    let assistant = install.dir.path().join("pacer-assistant-pacer");
    assert!(!assistant.exists());
    let output = install.run(&["self-repair", "--base", &feed.base], &feed.base, false);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(&assistant).unwrap(), script);
    assert_eq!(
        fs::metadata(&assistant).unwrap().permissions().mode() & 0o777,
        0o755
    );
    // Matching SHA256SUMS entry: manifest + SHA256SUMS + assistant binary.
    assert_eq!(feed.requests.load(Ordering::Relaxed), 3);
}

#[test]
fn checksum_and_smoke_failures_preserve_the_previous_core() {
    for bad_hash in [true, false] {
        let install = Install::new();
        let old = b"#!/bin/sh\necho 'pacer 0.0.1'\n";
        fs::write(install.core(), old).unwrap();
        fs::set_permissions(install.core(), fs::Permissions::from_mode(0o755)).unwrap();
        let script = if bad_hash {
            install.script()
        } else {
            b"#!/bin/sh\necho 'pacer 0.0.2'\n".to_vec()
        };
        let checksum = if bad_hash {
            "0".repeat(64)
        } else {
            hash(&script)
        };
        // Keep SHA256SUMS aligned with the (possibly poisoned) manifest so we exercise the
        // post-download checksum / version-smoke path rather than the sums cross-check.
        let os = if cfg!(target_os = "macos") {
            "darwin"
        } else {
            "linux"
        };
        let arch = if cfg!(target_arch = "aarch64") {
            "arm64"
        } else {
            "x64"
        };
        let file = format!("pacer-core-{os}-{arch}");
        let feed = Feed::altered(
            &install.version,
            &script,
            &checksum,
            None,
            |_| {},
            Some(format!("{checksum}  {file}\n")),
        );
        let output = install.run(&["self-repair"], &feed.base, false);
        assert!(!output.status.success());
        assert_eq!(fs::read(install.core()).unwrap(), old);
        assert!(!install.dir.path().join("pacer-core.new").exists());
    }
}

#[test]
fn sha256sums_disagree_or_missing_refuses_before_install() {
    let os = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };
    let core_file = format!("pacer-core-{os}-{arch}");
    let assistant_file = format!("pacer-assistant-pacer-{os}-{arch}");

    // Poisoned core manifest sha256 while SHA256SUMS still lists the real digest.
    {
        let install = Install::new();
        let old = b"#!/bin/sh\necho 'pacer 0.0.1'\n";
        fs::write(install.core(), old).unwrap();
        fs::set_permissions(install.core(), fs::Permissions::from_mode(0o755)).unwrap();
        let script = install.script();
        let real = hash(&script);
        let feed = Feed::altered(
            &install.version,
            &script,
            &real,
            None,
            |v| v["assets"][0]["companions"][0]["sha256"] = "0".repeat(64).into(),
            None,
        );
        let output = install.run(&["self-repair"], &feed.base, false);
        assert!(!output.status.success());
        let err = String::from_utf8_lossy(&output.stderr);
        assert!(
            err.contains("SHA256SUMS and manifest.json disagree"),
            "{err}"
        );
        assert_eq!(fs::read(install.core()).unwrap(), old);
        // manifest + SHA256SUMS only; binary never fetched.
        assert_eq!(feed.requests.load(Ordering::Relaxed), 2);
    }

    // Poisoned assistant manifest sha256 while SHA256SUMS still lists the real digest.
    {
        let install = Install::new();
        let script = install.script();
        let real = hash(&script);
        fs::write(install.core(), &script).unwrap();
        fs::set_permissions(install.core(), fs::Permissions::from_mode(0o755)).unwrap();
        let assistant = install.dir.path().join("pacer-assistant-pacer");
        assert!(!assistant.exists());
        let feed = Feed::altered(
            &install.version,
            &script,
            &real,
            Some((script.as_slice(), real.as_str())),
            |v| v["assets"][0]["nativePlugins"][0]["sha256"] = "0".repeat(64).into(),
            None,
        );
        let output = install.run(&["self-repair", "--base", &feed.base], &feed.base, false);
        assert!(!output.status.success());
        let err = String::from_utf8_lossy(&output.stderr);
        assert!(
            err.contains("SHA256SUMS and manifest.json disagree") && err.contains(&assistant_file),
            "{err}"
        );
        assert!(!assistant.exists());
        assert_eq!(fs::read(install.core()).unwrap(), script);
        assert_eq!(feed.requests.load(Ordering::Relaxed), 2);
    }

    // Assistant listed in manifest but absent from SHA256SUMS.
    {
        let install = Install::new();
        let script = install.script();
        let real = hash(&script);
        fs::write(install.core(), &script).unwrap();
        fs::set_permissions(install.core(), fs::Permissions::from_mode(0o755)).unwrap();
        let assistant = install.dir.path().join("pacer-assistant-pacer");
        assert!(!assistant.exists());
        let feed = Feed::altered(
            &install.version,
            &script,
            &real,
            Some((script.as_slice(), real.as_str())),
            |_| {},
            Some(format!("{real}  {core_file}\n")),
        );
        let output = install.run(&["self-repair", "--base", &feed.base], &feed.base, false);
        assert!(!output.status.success());
        let err = String::from_utf8_lossy(&output.stderr);
        assert!(
            err.contains("SHA256SUMS and manifest.json disagree") && err.contains(&assistant_file),
            "{err}"
        );
        assert!(!assistant.exists());
        assert_eq!(fs::read(install.core()).unwrap(), script);
        // manifest + SHA256SUMS; assistant binary never fetched.
        assert_eq!(feed.requests.load(Ordering::Relaxed), 2);
    }
}

#[test]
fn disabled_and_readonly_automatic_repair_do_not_contact_feed() {
    for readonly in [false, true] {
        let install = Install::new();
        let script = install.script();
        let feed = Feed::new(&install.version, &script, &hash(&script));
        if readonly {
            fs::set_permissions(install.dir.path(), fs::Permissions::from_mode(0o555)).unwrap();
        }
        let output = install.run(&["dashboard"], &feed.base, !readonly);
        if readonly {
            fs::set_permissions(install.dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("pacer-core is missing"));
        assert_eq!(feed.requests.load(Ordering::Relaxed), 0);
    }
}
