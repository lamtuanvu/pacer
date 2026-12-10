//! Supervised internal core, with a fresh credential for every generation.
//! Its secrets reach it on stdin, never in its environment ([`core_secrets`]).
#[cfg(feature = "core")]
use crate::core_secrets::{self, CoreSecrets};
use std::sync::Arc;
#[cfg(feature = "core")]
use std::{collections::HashMap, io, process::Stdio, time::Duration};
#[cfg(feature = "core")]
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    time::{Instant, timeout},
};
use tokio::{
    sync::{Mutex, RwLock, oneshot},
    task::JoinHandle,
};

type Target = Arc<RwLock<Option<(u16, String)>>>;
pub struct CoreChild {
    target: Target,
    stop: Mutex<Option<oneshot::Sender<()>>>,
    task: Mutex<Option<JoinHandle<()>>>,
}
impl CoreChild {
    /// Core-off: no child is ever started and no generation is ever announced,
    /// so [`CoreChild::target`] stays `None` for the life of the service.
    pub fn off() -> Self {
        Self {
            target: Arc::new(RwLock::new(None)),
            stop: Mutex::new(None),
            task: Mutex::new(None),
        }
    }
    #[cfg(test)]
    pub(super) fn unavailable() -> Self {
        Self {
            target: Arc::new(RwLock::new(None)),
            stop: Mutex::new(None),
            task: Mutex::new(None),
        }
    }
    #[cfg(test)]
    pub(super) fn at(port: u16, token: &str) -> Self {
        Self {
            target: Arc::new(RwLock::new(Some((port, token.to_owned())))),
            stop: Mutex::new(None),
            task: Mutex::new(None),
        }
    }
    pub async fn target(&self) -> Option<(u16, String)> {
        self.target.read().await.clone()
    }
    pub async fn shutdown(&self) {
        if let Some(stop) = self.stop.lock().await.take() {
            let _ = stop.send(());
        }
        if let Some(task) = self.task.lock().await.take() {
            let _ = task.await;
        }
    }
}
#[cfg(feature = "core")]
impl CoreChild {
    /// `owner_key` is the native plugin owner's credential, for every generation.
    pub fn spawn(
        core: Vec<String>,
        env: HashMap<String, String>,
        owner_key: Option<String>,
    ) -> Self {
        Self::spawn_inner(
            core,
            env,
            owner_key,
            #[cfg(target_os = "macos")]
            None,
        )
    }
    #[cfg(target_os = "macos")]
    pub fn spawn_native(
        core: Vec<String>,
        env: HashMap<String, String>,
        owner_key: Option<String>,
        native: Arc<super::native_context::NativeContext>,
    ) -> Self {
        Self::spawn_inner(core, env, owner_key, Some(native))
    }
    fn spawn_inner(
        core: Vec<String>,
        env: HashMap<String, String>,
        owner_key: Option<String>,
        #[cfg(target_os = "macos")] native: Option<Arc<super::native_context::NativeContext>>,
    ) -> Self {
        let target = Arc::new(RwLock::new(None));
        let (stop, mut stopped) = oneshot::channel();
        let shared = target.clone();
        let task = tokio::spawn(async move {
            let mut delay = 1;
            loop {
                let mut healthy_since = None;
                let token = hex::encode(rand::random::<[u8; 32]>());
                let secrets = CoreSecrets {
                    internal_token: Some(token.clone()),
                    owner_key: owner_key.clone(),
                    native_config_sync_key: None,
                };
                #[cfg(target_os = "macos")]
                let result = if let Some(native) = &native {
                    command(&core, &env)
                        .and_then(|mut command| native.start(&mut command, secrets.frame()))
                        .map(|(child, control)| (child, Some(control)))
                } else {
                    start(&core, &env).map(|child| (child, None))
                };
                #[cfg(not(target_os = "macos"))]
                let result = start(&core, &env).map(|child| (child, None::<JoinHandle<()>>));
                match result {
                    Ok((mut child, control)) => {
                        let _native_control = ControlGuard(control);
                        // Child::wait closes stdin unless its handle has been taken.
                        // Keep ownership until this generation exits or is terminated.
                        let mut ownership = child.stdin.take();
                        let ready = async {
                            // A paired native core gets its frame on the parent channel instead.
                            if let Some(stdin) = ownership.as_mut() {
                                core_secrets::send(stdin, &secrets).await?;
                            }
                            let stdout = child
                                .stdout
                                .take()
                                .ok_or_else(|| io::Error::other("missing core stdout"))?;
                            let mut reader = BufReader::new(stdout);
                            let mut line = String::new();
                            reader.read_line(&mut line).await?;
                            let value: serde_json::Value = serde_json::from_str(&line)?;
                            let port = value["internal"]["port"]
                                .as_u64()
                                .and_then(|n| u16::try_from(n).ok())
                                .filter(|n| *n != 0)
                                .ok_or_else(|| io::Error::other("invalid core announcement"))?;
                            Ok::<_, io::Error>((port, reader))
                        };
                        let ready = tokio::select! {
                            _ = &mut stopped => { terminate(&mut child).await; return; }
                            ready = timeout(Duration::from_secs(15), ready) => ready,
                        };
                        match ready {
                            Ok(Ok((port, mut stdout))) => {
                                healthy_since = Some(Instant::now());
                                // Only this child holds the credential, read from its stdin.
                                *shared.write().await = Some((port, token));
                                let copy = tokio::spawn(async move {
                                    let mut output = tokio::io::stdout();
                                    let mut line = Vec::new();
                                    loop {
                                        line.clear();
                                        match stdout.read_until(b'\n', &mut line).await {
                                            Ok(0) => break,
                                            Ok(_) => {
                                                if output.write_all(&line).await.is_err()
                                                    || output.flush().await.is_err()
                                                {
                                                    break;
                                                }
                                            }
                                            Err(error) => {
                                                eprintln!("pacer: core stdout: {error}");
                                                break;
                                            }
                                        }
                                    }
                                });
                                tokio::select! {
                                    _ = &mut stopped => { *shared.write().await = None; terminate(&mut child).await; copy.abort(); return; }
                                    result = child.wait() => { if let Err(error) = result { eprintln!("pacer: core wait: {error}"); } }
                                }
                                *shared.write().await = None;
                                // A descendant can keep the dead generation's stdout open.
                                // Its pipe must never prevent starting a replacement core.
                                copy.abort();
                                let _ = copy.await;
                            }
                            _ => {
                                eprintln!("pacer: core did not announce its listener");
                                terminate(&mut child).await;
                            }
                        }
                    }
                    Err(error) => eprintln!("pacer: core start: {error}"),
                }
                if healthy_since.is_some_and(|since| since.elapsed() >= Duration::from_secs(60)) {
                    delay = 1;
                }
                tokio::select! { _ = &mut stopped => return, _ = tokio::time::sleep(Duration::from_secs(delay)) => {} }
                delay = (delay * 2).min(30);
            }
        });
        Self {
            target,
            stop: Mutex::new(Some(stop)),
            task: Mutex::new(Some(task)),
        }
    }
}
#[cfg(feature = "core")]
struct ControlGuard(Option<JoinHandle<()>>);
#[cfg(feature = "core")]
impl Drop for ControlGuard {
    fn drop(&mut self) {
        if let Some(task) = &self.0 {
            task.abort();
        }
    }
}
#[cfg(feature = "core")]
fn start(core: &[String], env: &HashMap<String, String>) -> io::Result<Child> {
    command(core, env)?.spawn()
}
#[cfg(feature = "core")]
fn command(core: &[String], env: &HashMap<String, String>) -> io::Result<Command> {
    let (program, args) = core
        .split_first()
        .ok_or_else(|| io::Error::other("empty core argv"))?;
    let mut command = Command::new(program);
    command
        .args(args)
        .args(["serve", "--internal"])
        .env_clear()
        .envs(env)
        .env_remove("BUN_OPTIONS")
        .env_remove("NODE_OPTIONS")
        .env_remove("PACER_INTERNAL_NATIVE_BOOTSTRAP")
        .env("PACER_INTERNAL_PARENT_PIPE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    core_secrets::announce(&mut command);
    Ok(command)
}
#[cfg(feature = "core")]
async fn terminate(child: &mut Child) {
    if let Some(pid) = child.id() {
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()
            .await;
    }
    if timeout(Duration::from_secs(5), child.wait()).await.is_err() {
        let _ = child.kill().await;
    }
}

#[cfg(test)]
#[cfg(feature = "core")]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    #[tokio::test]
    async fn generic_core_cannot_inherit_native_bootstrap_authority() {
        let child = start(
            &[
                "/bin/sh".into(),
                "-c".into(),
                "printf '%s' \"$PACER_INTERNAL_NATIVE_BOOTSTRAP\"".into(),
            ],
            &HashMap::from([("PACER_INTERNAL_NATIVE_BOOTSTRAP".into(), "untrusted".into())]),
        )
        .unwrap();
        let output = child.wait_with_output().await.unwrap();
        assert!(output.status.success());
        assert!(output.stdout.is_empty());
    }
    #[tokio::test]
    async fn secrets_reach_core_on_stdin_and_never_in_its_environment() {
        let dir = tempfile::tempdir().unwrap();
        let owner = "c".repeat(64);
        let secrets = |token: &str| CoreSecrets {
            internal_token: Some(token.into()),
            owner_key: Some(owner.clone()),
            native_config_sync_key: None,
        };
        let length = secrets(&"0".repeat(64)).frame().len();
        let mut env = HashMap::from([("OUT".into(), dir.path().to_string_lossy().into_owned())]);
        for name in core_secrets::SECRET_ENV {
            env.insert(name.into(), "inherited".into());
        }
        let core = CoreChild::spawn(
            vec![
                "/bin/sh".into(),
                "-c".into(),
                format!(
                    "env > \"$OUT/env\"; head -c {length} > \"$OUT/frame\"; printf '{{\"internal\":{{\"port\":12345}}}}\\n'; exec sleep 5"
                ),
            ],
            env,
            Some(owner.clone()),
        );
        let (_, token) = ready(&core).await;
        let env = std::fs::read_to_string(dir.path().join("env")).unwrap();
        for name in core_secrets::SECRET_ENV {
            assert!(
                !env.lines()
                    .any(|line| line.starts_with(&format!("{name}="))),
                "{name} reached the core's environment"
            );
        }
        assert!(!env.contains(&token) && !env.contains(&owner));
        assert!(env.lines().any(|line| line == "PACER_CORE_SECRETS=stdin/1"));
        let frame = std::fs::read(dir.path().join("frame")).unwrap();
        assert_eq!(frame, secrets(&token).frame());
        core.shutdown().await;
    }
    async fn ready(core: &CoreChild) -> (u16, String) {
        timeout(Duration::from_secs(4), async {
            loop {
                if let Some(target) = core.target().await {
                    return target;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap()
    }
    #[tokio::test]
    async fn restarts_with_new_credential_and_shuts_down() {
        let core = CoreChild::spawn(
            vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf '{\"internal\":{\"port\":12345}}\\n'; exec sleep 0.2".into(),
            ],
            HashMap::new(),
            None,
        );
        let first = ready(&core).await;
        assert_eq!(first.0, 12345);
        assert_eq!(first.1.len(), 64);
        // Observe the supervisor clearing the exited generation instead of assuming
        // the child and its waiter run within a fixed CI scheduling window.
        timeout(Duration::from_secs(4), async {
            while core.target().await.is_some() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("exited core generation was not cleared"));
        let second = ready(&core).await;
        assert_ne!(first.1, second.1);
        core.shutdown().await;
        assert!(core.target().await.is_none());
    }
    #[tokio::test]
    async fn inherited_stdout_does_not_block_restart() {
        let dir = tempfile::tempdir().unwrap();
        let pids = dir.path().join("pids");
        let core = CoreChild::spawn(
            vec!["/bin/sh".into(), "-c".into(),
                "sleep 10 & echo $! >> \"$PIDS\"; printf '{\"internal\":{\"port\":12345}}\\n'; exec sleep 0.1".into()],
            HashMap::from([("PIDS".into(), pids.to_string_lossy().into_owned())]),
            None,
        );
        let first = ready(&core).await;
        let restarted = timeout(Duration::from_secs(3), async {
            loop {
                if core
                    .target()
                    .await
                    .is_some_and(|target| target.1 != first.1)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        for pid in std::fs::read_to_string(pids).unwrap().lines() {
            let _ = Command::new("kill").args(["-TERM", pid]).status().await;
        }
        core.shutdown().await;
        assert!(
            restarted.is_ok(),
            "inherited stdout prevented a new core generation"
        );
    }
}
