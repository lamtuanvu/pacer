#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used)]
//! Attach owns only private PTYs, stub session sockets and sandbox CLI children.
use nix::{
    sys::{
        signal::{Signal, kill},
        termios::{LocalFlags, tcgetattr},
    },
    unistd::Pid,
};
use pacer_acceptance::{Opts, Sandbox};
use std::{
    fs,
    os::{fd::AsFd, unix::net::UnixListener},
    process::Stdio,
    time::Duration,
};

const TERMINAL: &str = "33333333-3333-4333-8333-333333333333";
#[test]
fn every_terminal_exit_signal_restores_the_private_pty() {
    for signal in [
        Signal::SIGINT,
        Signal::SIGTERM,
        Signal::SIGHUP,
        Signal::SIGQUIT,
        Signal::SIGTSTP,
        Signal::SIGTTIN,
        Signal::SIGTTOU,
        Signal::SIGUSR1,
        Signal::SIGUSR2,
        Signal::SIGALRM,
        Signal::SIGVTALRM,
        Signal::SIGPROF,
        Signal::SIGXCPU,
        Signal::SIGXFSZ,
        Signal::SIGPIPE,
    ] {
        let sb = Sandbox::new(Opts::core_off());
        let dir = sb.pacer_home().join("terminals").join(TERMINAL);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("session.log"), "").unwrap();
        fs::write(
            dir.join("record.json"),
            serde_json::json!({"id":TERMINAL,"state":"open"}).to_string(),
        )
        .unwrap();
        let socket = sb.scratch("sockets").join("viewer.sock");
        fs::write(dir.join("session.sock.path"), socket.to_str().unwrap()).unwrap();
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let pty = nix::pty::openpty(None, None).unwrap();
        let original = tcgetattr(&pty.slave).unwrap();
        let input = Stdio::from(pty.slave.as_fd().try_clone_to_owned().unwrap());
        let mut child = sb.terminal_cli(&["attach", TERMINAL], input);
        let mut peer = None;
        assert!(
            sb.wait_until(Duration::from_secs(5), || {
                if peer.is_none() {
                    peer = listener.accept().ok().map(|(stream, _)| stream);
                }
                peer.is_some()
                    && !tcgetattr(&pty.slave)
                        .unwrap()
                        .local_flags
                        .contains(LocalFlags::ICANON)
            }),
            "viewer never entered raw mode for {signal:?}"
        );
        kill(Pid::from_raw(child.pid() as i32), signal).unwrap();
        assert_eq!(
            child.wait(Duration::from_secs(5)),
            Some(128 + signal as i32)
        );
        assert_restored(&tcgetattr(&pty.slave).unwrap(), &original);
    }
}

#[test]
fn read_only_viewer_can_detach_and_restores_termios() {
    use std::io::Write;
    let sb = Sandbox::new(Opts::core_off());
    let dir = sb.pacer_home().join("terminals").join(TERMINAL);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("session.log"), "").unwrap();
    fs::write(
        dir.join("record.json"),
        serde_json::json!({"id":TERMINAL,"state":"open"}).to_string(),
    )
    .unwrap();
    let socket = sb.scratch("sockets").join("viewer.sock");
    fs::write(dir.join("session.sock.path"), socket.to_str().unwrap()).unwrap();
    let listener = UnixListener::bind(socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let pty = nix::pty::openpty(None, None).unwrap();
    let original = tcgetattr(&pty.slave).unwrap();
    let mut master = std::fs::File::from(pty.master);
    let mut child = sb.terminal_cli(
        &["attach", TERMINAL, "--read-only"],
        Stdio::from(pty.slave.as_fd().try_clone_to_owned().unwrap()),
    );
    let mut peer = None;
    assert!(sb.wait_until(Duration::from_secs(5), || {
        if peer.is_none() {
            peer = listener.accept().ok().map(|(s, _)| s);
        }
        peer.is_some()
            && !tcgetattr(&pty.slave)
                .unwrap()
                .local_flags
                .contains(LocalFlags::ICANON)
    }));
    master.write_all(b"q").unwrap();
    assert_eq!(child.wait(Duration::from_secs(5)), Some(0));
    assert_restored(&tcgetattr(&pty.slave).unwrap(), &original);
}

fn assert_restored(actual: &nix::sys::termios::Termios, original: &nix::sys::termios::Termios) {
    assert_eq!(
        actual.local_flags & !LocalFlags::PENDIN,
        original.local_flags & !LocalFlags::PENDIN
    );
    assert_eq!(actual.input_flags, original.input_flags);
    assert_eq!(actual.output_flags, original.output_flags);
    assert_eq!(actual.control_flags, original.control_flags);
    assert_eq!(actual.control_chars, original.control_chars);
}
