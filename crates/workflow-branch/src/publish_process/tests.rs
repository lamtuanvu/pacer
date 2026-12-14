#![allow(clippy::unwrap_used)]
use super::*;
use std::os::unix::net::UnixStream;
#[test]
fn output_reader_finishes_when_command_is_done_even_with_inherited_pipe_open() {
    let (reader, mut inherited) = UnixStream::pair().unwrap();
    inherited.write_all(b"complete output").unwrap();
    let done = Arc::new(AtomicBool::new(true));
    let start = Instant::now();
    let output = drain(reader, done, start + Duration::from_secs(2))
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(output, "complete output");
    assert!(start.elapsed() < Duration::from_secs(1));
    drop(inherited);
}
#[test]
fn output_is_capped_while_excess_bytes_are_drained() {
    let (reader, mut writer) = UnixStream::pair().unwrap();
    let output = drain(
        reader,
        Arc::new(AtomicBool::new(false)),
        Instant::now() + Duration::from_secs(5),
    );
    let write = std::thread::spawn(move || writer.write_all(&vec![b'x'; 2 * 1024 * 1024]));
    write.join().unwrap().unwrap();
    let captured = output.join().unwrap().unwrap();
    assert_eq!(captured.len(), 1024 * 1024);
    assert!(captured.bytes().all(|b| b == b'x'));
}
