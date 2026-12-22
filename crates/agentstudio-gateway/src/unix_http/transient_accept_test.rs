use super::*;
use crate::clock_tracker::TrackedClock;
use rustix::io::Errno;
use std::collections::VecDeque;
use tokio::net::UnixStream;

#[test]
fn only_transient_accept_errors_are_retried() {
    use io::ErrorKind::*;
    for error in [Errno::MFILE, Errno::NFILE] {
        assert!(transient_accept(&error.into()));
    }
    for kind in [ConnectionAborted, ConnectionReset, Interrupted, WouldBlock] {
        assert!(transient_accept(&kind.into()));
    }
    for error in [Errno::BADF, Errno::INVAL, Errno::ACCESS] {
        assert!(!transient_accept(&error.into()));
    }
}

struct ScriptedAccept {
    results: VecDeque<io::Result<UnixStream>>,
    attempts: tokio::sync::mpsc::UnboundedSender<u64>,
    clock: TrackedClock,
}

impl UnixAccept for ScriptedAccept {
    async fn accept_stream(&mut self) -> io::Result<UnixStream> {
        self.attempts.send(self.clock.now().as_millis()).unwrap();
        self.results.pop_front().expect("unexpected accept retry")
    }
}

#[tokio::test]
async fn transient_accepts_back_off_serve_real_requests_and_stop_during_backoff() {
    watchdog(Duration::from_secs(5), exercise_accept_loop())
        .await
        .unwrap();
}

async fn exercise_accept_loop() {
    let clock = TrackedClock::default();
    let (socket, mut peer) = UnixStream::pair().unwrap();
    let (attempts, mut observed) = tokio::sync::mpsc::unbounded_channel();
    let listener = ScriptedAccept {
        results: VecDeque::from([
            Err(Errno::MFILE.into()),
            Err(Errno::NFILE.into()),
            Err(io::ErrorKind::ConnectionAborted.into()),
            Ok(socket),
            Err(Errno::MFILE.into()),
        ]),
        attempts,
        clock: clock.clone(),
    };
    let service = GatewayService::new(
        Arc::new(FixtureSessionSource::default()),
        GatewayScope::Single(fixture_target()),
        ReadLimits::CANDIDATE,
        Arc::new(clock.clone()),
    );
    let stop = CancellationToken::new();
    let worker = tokio::spawn(serve_accept_loop(
        listener,
        service,
        Arc::new(GatewayPeerAuth::FixtureUidOnly),
        stop.clone(),
    ));
    for at in [0, 50, 100] {
        assert_eq!(observed.recv().await, Some(at));
        clock.until_sleeping(1).await;
        clock.advance(Duration::from_millis(49));
        tokio::task::yield_now().await;
        assert!(observed.try_recv().is_err());
        clock.advance(Duration::from_millis(1));
    }
    assert_eq!(observed.recv().await, Some(150));
    let request = unary_request(
        r#"{"jsonrpc":"2.0","id":"stats","method":"tools/call","params":{"name":"gateway_stats","arguments":{}}}"#,
    );
    peer.write_all(&request).await.unwrap();
    let mut response = String::new();
    peer.read_to_string(&mut response).await.unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    assert!(response.contains("\"pageRequestsTotal\""));
    assert_eq!(observed.recv().await, Some(150));
    clock.until_sleeping(1).await;
    stop.cancel();
    worker.await.unwrap().unwrap();
    assert_eq!(clock.now().as_millis(), 150);
    clock.until_sleeping(0).await;
}
