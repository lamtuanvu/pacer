#![allow(clippy::unwrap_used)]
use super::*;
use crate::clock::sample;
use std::{io, os::unix::process::CommandExt, process::Child};

/// A process group of our own whose leader ignores TERM when it is `deaf`.
struct Agent(Child);

impl Agent {
    fn start(dir: &Path, deaf: bool) -> Self {
        let trap = if deaf { "trap '' TERM;" } else { "" };
        let child = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                &format!("{trap} echo r; while :; do /bin/sleep 0.1; done"),
            ])
            .stdout(std::process::Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        Self(child).recorded(dir)
    }

    /// Once it says it is ready, its identity is saved as its host saves it.
    fn recorded(self, dir: &Path) -> Self {
        let mut agent = self;
        let mut ready = [0; 1];
        io::Read::read_exact(agent.0.stdout.as_mut().unwrap(), &mut ready).unwrap();
        let pid = agent.0.id() as i32;
        std::fs::write(dir.join("child"), pid.to_string()).unwrap();
        let identity = Evidence::read(pid).unwrap();
        identity.save(&dir.join("child.identity")).unwrap();
        agent
    }

    /// Reaps it in the background, as init does for an agent without its host.
    fn orphan(self) -> std::thread::JoinHandle<()> {
        let mut child = self.0;
        std::thread::spawn(move || {
            let _ = child.wait();
        })
    }
}

fn broken(_: i32) -> io::Result<Evidence> {
    Err(io::Error::other("ps cannot run"))
}

const GRACE: Duration = Duration::from_millis(1500);

#[test]
fn an_orphaned_agent_is_stopped_even_when_it_ignores_the_first_signal() {
    for deaf in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let agent = Agent::start(dir.path(), deaf);
        assert_eq!(super::agent(dir.path()), Life::Alive);
        let reaped = agent.orphan();
        assert_eq!(stop_agent(dir.path(), GRACE), Life::Gone, "deaf: {deaf}");
        reaped.join().unwrap();
        assert_eq!(super::agent(dir.path()), Life::Gone);
    }
}

#[test]
fn a_pid_with_another_birth_is_never_signalled() {
    let dir = tempfile::tempdir().unwrap();
    let mut other = Agent::start(dir.path(), false);
    let mut identity = Evidence::load(&dir.path().join("child.identity")).unwrap();
    identity.birth = "Thu Jan 1 00:00:00 1970".into();
    identity.save(&dir.path().join("child.identity")).unwrap();
    assert_eq!(stop_agent(dir.path(), GRACE), Life::Gone);
    assert!(
        other.0.try_wait().unwrap().is_none(),
        "a stranger was killed"
    );
    // Nor one whose birth was never saved: that is not known to be the agent.
    std::fs::write(dir.path().join("child.identity"), "torn").unwrap();
    assert_eq!(stop_agent(dir.path(), GRACE), Life::Unknown);
    assert!(other.0.try_wait().unwrap().is_none());
    other.0.kill().unwrap();
    other.0.wait().unwrap();
}

#[test]
fn a_ps_that_fails_never_makes_a_living_process_dead() {
    let dir = tempfile::tempdir().unwrap();
    let mut agent = Agent::start(dir.path(), false);
    assert_eq!(agent_with(dir.path(), &broken), Life::Unknown);
    assert_eq!(stop_agent_with(dir.path(), GRACE, &broken), Life::Unknown);
    assert!(agent.0.try_wait().unwrap().is_none(), "signalled on doubt");
    let mut state = sample(None);
    state.alive = false;
    state.pid = Some(agent.0.id().into());
    assert!(!host_gone_with(&state, &broken));
    // The system answers and it is not the host any more.
    assert!(host_gone(&state));
    agent.0.kill().unwrap();
    agent.0.wait().unwrap();
    // A process that is really gone needs no `ps` to say so.
    assert_eq!(agent_with(dir.path(), &broken), Life::Gone);
    assert!(host_gone_with(&state, &broken));
}

#[test]
fn a_run_that_never_had_an_agent_has_none_and_a_torn_record_is_unknown() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(agent(dir.path()), Life::Gone);
    // The host died between the two writes: the identity alone names the agent.
    let mut started = Agent::start(dir.path(), false);
    std::fs::remove_file(dir.path().join("child")).unwrap();
    assert_eq!(agent(dir.path()), Life::Alive);
    started.0.kill().unwrap();
    started.0.wait().unwrap();
    std::fs::write(dir.path().join("child"), "").unwrap();
    assert_eq!(agent(dir.path()), Life::Unknown);
}

/// An agent that ends on TERM and a child of it, in its group, that does not. The child's pid is
/// in `leftover`.
fn with_a_deaf_child(dir: &Path) -> (Agent, i32) {
    let file = dir.join("leftover");
    let script = format!(
        "/bin/sh -c 'trap \"\" TERM; echo $$ > {0}.new; mv {0}.new {0}; while :; do /bin/sleep 0.1; done' >/dev/null & \
         while [ ! -f {0} ]; do /bin/sleep 0.05; done; echo r; wait",
        file.display()
    );
    let child = std::process::Command::new("/bin/sh")
        .args(["-c", &script])
        .stdout(std::process::Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    let agent = Agent(child).recorded(dir);
    let left = std::fs::read_to_string(file).unwrap().trim().parse();
    (agent, left.unwrap())
}

fn lives(pid: i32) -> bool {
    pacer_exec::procs::lookup(pid).is_some_and(|p| !p.is_dead())
}

#[test]
fn what_the_agent_started_ends_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let (agent, left) = with_a_deaf_child(dir.path());
    let reaped = agent.orphan();
    assert_eq!(stop_agent(dir.path(), GRACE), Life::Gone);
    reaped.join().unwrap();
    assert!(!lives(left), "a child outlived the stop");
}

#[test]
fn the_group_of_an_agent_that_was_gone_already_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let (mut agent, left) = with_a_deaf_child(dir.path());
    agent.0.kill().unwrap();
    agent.0.wait().unwrap();
    assert_eq!(stop_agent(dir.path(), GRACE), Life::Gone);
    assert!(lives(left), "a group nothing ties to the run was signalled");
    kill(Pid::from_raw(left), Signal::SIGKILL).unwrap();
}
