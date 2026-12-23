use std::sync::mpsc;

#[test]
fn shutdown_returns_while_a_blocking_worker_is_still_parked() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let (ready, entered) = mpsc::sync_channel(0);
    let (release, parked) = mpsc::channel::<()>();
    let (finished, exited) = mpsc::channel();
    let worker = runtime.spawn_blocking(move || {
        ready.send(()).unwrap();
        assert!(parked.recv().is_err());
        finished.send(()).unwrap();
    });
    entered.recv().unwrap();

    let outcome = super::run_with_background_shutdown(runtime, async { Ok::<(), ()>(()) });

    assert_eq!(outcome, Ok(()));
    assert!(!worker.is_finished());
    drop(release);
    exited.recv().unwrap();
}
