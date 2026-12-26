use rustix::{
    pipe::pipe,
    stdio::{dup2_stderr, stderr},
};

#[test]
fn a_status_line_without_a_reader_does_not_end_the_daemon() {
    let kept = stderr().try_clone_to_owned().unwrap();
    let (reader, writer) = pipe().unwrap();
    drop(reader);
    dup2_stderr(&writer).unwrap();

    let outcome = std::panic::catch_unwind(|| crate::status_line!("daemon-stats {}", 1));

    dup2_stderr(&kept).unwrap();
    assert!(outcome.is_ok());
}
