use super::{exchange, frame, read_expected, run_byte_relay};
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::{TestCase, generators as gs};
use std::io::{Error, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
    mpsc,
};
use std::time::Duration;

const WATCHDOG: Duration = Duration::from_secs(5);
const LABELS: &[&str] = &[
    "open",
    "connect error",
    "data",
    "half-close",
    "reset",
    "upstream EOF",
    "crossed data",
    "crossed EOF",
    "crossed reset",
    "eight",
    "ninth",
    "future",
    "zero",
    "reuse",
    "malformed",
    "idle",
    "clean",
];

struct Slot {
    id: u32,
    peer: UnixStream,
    half_closed: bool,
}

fn expect_peer_eof(peer: &UnixStream) {
    use rustix::event::{PollFd, PollFlags, poll};
    use rustix::net::{RecvFlags, recv};

    // Wait once for the relay's shutdown. A second blocking read would
    // give a stuck stream another full watchdog interval.
    let mut readiness = [PollFd::new(peer, PollFlags::IN)];
    let timeout = WATCHDOG.try_into().unwrap();
    assert_eq!(
        poll(&mut readiness, Some(&timeout)).unwrap(),
        1,
        "missing peer EOF"
    );
    let (_, bytes) = recv(peer, &mut [0_u8][..], RecvFlags::DONTWAIT).unwrap();
    assert_eq!(bytes, 0, "unexpected data instead of EOF");
}

fn open(ui: &mut UnixStream, connections: &mpsc::Receiver<UnixStream>, id: u32) -> Slot {
    ui.write_all(&frame(id, 1, &[])).unwrap();
    let mut peer = connections.recv_timeout(WATCHDOG).unwrap();
    peer.set_read_timeout(Some(WATCHDOG)).unwrap();
    // This connection must be associated with this ID, even after a slot swap.
    peer.write_all(&[42]).unwrap();
    read_expected(ui, &frame(id, 2, &[42]));
    Slot {
        id,
        peer,
        half_closed: false,
    }
}

fn history(case: TestCase, reach: &mut ReachTracker) {
    let (mut ui, parent) = UnixStream::pair().unwrap();
    ui.set_read_timeout(Some(WATCHDOG)).unwrap();
    let (connect, connections) = mpsc::channel();
    let seconds = Arc::new(AtomicU64::new(0));
    let clock = seconds.clone();
    let reject = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fail_next = reject.clone();
    let worker = std::thread::spawn(move || {
        run_byte_relay(
            parent,
            || {
                if fail_next.swap(false, Ordering::SeqCst) {
                    return Err(ErrorKind::ConnectionRefused.into());
                }
                let (fd, peer) = UnixStream::pair()?;
                connect.send(peer).map_err(Error::other)?;
                Ok(fd.into())
            },
            || Duration::from_secs(clock.load(Ordering::SeqCst)),
            || Ok(false),
        )
    });

    // The model retains half-closed slots, but retired IDs never consume capacity.
    let mut high = case.draw(gs::integers::<u32>().max_value(u32::MAX - 128));
    let mut active = Vec::new();
    let mut retired = Vec::new();
    let mut reset_peers = Vec::new();
    let mut observed = Vec::new();
    for _ in 0..case.draw(gs::integers::<u8>().min_value(1).max_value(24)) {
        let action = case.draw(gs::integers::<u8>().max_value(7));
        if action == 7 && !active.is_empty() && active.len() < 8 {
            high += 1;
            reject.store(true, Ordering::SeqCst);
            ui.write_all(&frame(high, 1, &[])).unwrap();
            read_expected(&mut ui, &frame(high, 4, &[]));
            retired.push(high);
            observed.push("connect error");
            continue;
        }
        if active.is_empty() || (action == 0 && active.len() < 8) {
            high += case.draw(gs::integers::<u32>().min_value(1).max_value(3));
            active.push(open(&mut ui, &connections, high));
            observed.push("open");
            continue;
        }
        let index = case.draw(gs::integers::<usize>().max_value(active.len() - 1));
        let slot = &mut active[index];
        let id = slot.id;
        match action {
            1 if !slot.half_closed => {
                let payload = case.draw(gs::integers::<u64>()).to_le_bytes();
                ui.write_all(&frame(id, 2, &payload)).unwrap();
                read_expected(&mut slot.peer, &payload);
                observed.push("data");
            }
            2 if !slot.half_closed => {
                ui.write_all(&frame(id, 3, &[])).unwrap();
                expect_peer_eof(&slot.peer);
                slot.half_closed = true;
                slot.peer.write_all(b"r").unwrap();
                read_expected(&mut ui, &frame(id, 2, b"r"));
                observed.push("half-close");
            }
            3 => {
                ui.write_all(&frame(id, 4, &[])).unwrap();
                expect_peer_eof(&slot.peer);
                // For a half-closed stream read() already sees EOF. Dropping this
                // peer now could send an independent EOF ahead of the pending RESET.
                reset_peers.push(active.remove(index).peer);
                retired.push(id);
                observed.push("reset");
            }
            4..=6 if !retired.is_empty() => {
                let old = retired[case.draw(gs::integers::<usize>().max_value(retired.len() - 1))];
                let (op, bytes, label) = match action {
                    4 => (2, frame(high + 1, 1, &[]), "crossed data"),
                    5 => (3, vec![], "crossed EOF"),
                    _ => (4, vec![], "crossed reset"),
                };
                ui.write_all(&frame(old, op, &bytes)).unwrap();
                // The next accepted OPEN below (or a clean ending) witnesses survival.
                observed.push(label);
            }
            _ => {
                drop(active.remove(index));
                read_expected(&mut ui, &frame(id, 3, &[]));
                retired.push(id);
                observed.push("upstream EOF");
            }
        }
    }
    let ending = case.draw(gs::integers::<u8>().max_value(6));
    if active.len() == 8 {
        let old = active.remove(0);
        drop(old.peer);
        read_expected(&mut ui, &frame(old.id, 3, &[]));
    }
    high += 1;
    active.push(open(&mut ui, &connections, high));
    assert!(connections.try_recv().is_err());
    // The new connection acknowledges all preceding RESETs.
    for mut peer in reset_peers {
        assert!(peer.write_all(b"no longer connected").is_err());
    }
    for label in observed {
        reach.mark(label)
    }
    let (label, last, error) = match ending {
        0 => {
            while active.len() < 8 {
                high += 1;
                active.push(open(&mut ui, &connections, high));
            }
            reach.mark("eight");
            (
                "ninth",
                frame(high + 1, 1, &[]),
                Some(ErrorKind::InvalidData),
            )
        }
        1 => (
            "future",
            frame(
                high + 1,
                case.draw(gs::integers::<u8>().min_value(2).max_value(4)),
                &[],
            ),
            Some(ErrorKind::InvalidData),
        ),
        2 => (
            "zero",
            frame(
                0,
                case.draw(gs::integers::<u8>().min_value(1).max_value(4)),
                &[],
            ),
            Some(ErrorKind::InvalidData),
        ),
        3 => (
            "reuse",
            frame(
                case.draw(gs::integers::<u32>().min_value(1).max_value(high)),
                1,
                &[],
            ),
            Some(ErrorKind::InvalidData),
        ),
        4 => (
            "malformed",
            frame(high, case.draw(gs::integers::<u8>().min_value(5)), &[]),
            Some(ErrorKind::InvalidData),
        ),
        5 => {
            seconds.store(
                case.draw(gs::integers::<u64>().min_value(86501)),
                Ordering::SeqCst,
            );
            ("idle", vec![], Some(ErrorKind::TimedOut))
        }
        _ => {
            seconds.store(
                if case.draw(gs::booleans()) {
                    86400
                } else {
                    86500
                },
                Ordering::SeqCst,
            );
            ("clean", vec![], None)
        }
    };
    ui.write_all(&last).unwrap();
    // A terminal violation can already have disconnected the other endpoint.
    drop(ui);
    assert_eq!(
        worker.join().unwrap().err().map(|e| e.kind()),
        error,
        "{label}"
    );
    assert!(connections.try_recv().is_err());
    for slot in active {
        expect_peer_eof(&slot.peer);
    }
    reach.mark(label);
}

#[test]
fn generated_relay_histories_match_the_stream_model() {
    let mut reach = ReachTracker::new(LABELS);
    hegel::Hegel::new(|case| history(case, &mut reach))
        .settings(campaign_settings("FD 3 relay histories", 1000))
        .run();
    eprintln!("{reach:?}");
    reach.assert_all_reached();
}

#[test]
fn released_ids_still_require_valid_lengths() {
    hegel::hegel(|case| {
        let id = case.draw(gs::integers::<u32>().min_value(1));
        let op = case.draw(gs::integers::<u8>().min_value(2).max_value(4));
        let size = case.draw(gs::integers::<u32>().min_value(if op == 2 { 16385 } else { 1 }));
        let mut bad = frame(id, op, &[]);
        bad[5..].copy_from_slice(&size.to_le_bytes());
        let (peer, fd) = UnixStream::pair().unwrap();
        let mut connection = Some(fd);
        let result = exchange([frame(id, 1, &[]), frame(id, 4, &[]), bad].concat(), || {
            Ok(connection.take().unwrap().into())
        });
        assert!(connection.is_none());
        assert_eq!(result.unwrap_err().kind(), ErrorKind::InvalidData);
        drop(peer);
    });
}
