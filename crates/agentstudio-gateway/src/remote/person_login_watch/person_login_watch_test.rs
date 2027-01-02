use std::os::unix::fs::symlink;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use agentstudio_gateway_core::remote::login_pause::{LoginPauseCoordinator, LoginPauseStatus};
use agentstudio_link_quiche::{LinkClock, ManualLinkClock};
use agentstudio_router_broker::{fresh_id, peer_transport::PERSON_LOGIN_READY_FILENAME};
use futures_util::FutureExt;

use super::{read_login_ready_marker, watch_person_login_ready_with_reader};

#[test]
fn read_login_ready_marker_handles_valid_missing_malformed_oversized_and_symlink_safely() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(PERSON_LOGIN_READY_FILENAME);

    assert_eq!(read_login_ready_marker(&path), None);

    let u1 = fresh_id(1_796_691_000_000);
    std::fs::write(&path, format!("{u1}\n")).unwrap();
    assert_eq!(read_login_ready_marker(&path), Some(u1));

    std::fs::write(&path, "not-a-uuid").unwrap();
    assert_eq!(read_login_ready_marker(&path), None);

    std::fs::write(&path, "x".repeat(256)).unwrap();
    assert_eq!(read_login_ready_marker(&path), None);

    let link_path = dir.path().join("link-marker");
    std::fs::write(&path, u1.to_string()).unwrap();
    symlink(&path, &link_path).unwrap();
    assert_eq!(read_login_ready_marker(&link_path), None);
}

#[test]
fn read_login_ready_marker_returns_none_without_blocking_on_fifo() {
    let dir = tempfile::tempdir().unwrap();
    let fifo_path = dir.path().join(PERSON_LOGIN_READY_FILENAME);
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo_path)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(read_login_ready_marker(&fifo_path), None);
}

#[tokio::test]
async fn watcher_performs_zero_reads_while_active_checks_immediately_on_pause_and_polls_at_two_seconds()
 {
    let dir = tempfile::tempdir().unwrap();
    let marker_path = dir.path().join(PERSON_LOGIN_READY_FILENAME);
    let u1 = fresh_id(1_796_691_000_000);
    let u3 = fresh_id(1_796_691_060_000);
    std::fs::write(&marker_path, u1.to_string()).unwrap();

    let clock = ManualLinkClock::at_unix_ms(1_796_691_000_000);
    let coordinator = Arc::new(LoginPauseCoordinator::new());
    let mut wake_rx = coordinator.subscribe_wake();
    let reads = Arc::new(AtomicUsize::new(0));
    let read_counter = reads.clone();
    let path_for_reader = marker_path.clone();

    let mut watcher = Box::pin(watch_person_login_ready_with_reader(
        Arc::new(clock.clone()),
        coordinator.clone(),
        move || {
            read_counter.fetch_add(1, Ordering::SeqCst);
            read_login_ready_marker(&path_for_reader)
        },
    ));

    // Active: advancing clock triggers ZERO file reads.
    assert!(futures_util::poll!(&mut watcher).is_pending());
    clock.advance(Duration::from_secs(60));
    assert!(futures_util::poll!(&mut watcher).is_pending());
    assert_eq!(reads.load(Ordering::SeqCst), 0);

    // Earlier healthy login u1 captured as baseline -> entering pause reads once immediately
    // and does NOT false-wake.
    let (entered, _) = coordinator.enter_or_advance_pause(clock.now(), Some(u1));
    assert!(entered);
    assert!(futures_util::poll!(&mut watcher).is_pending());
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert!(coordinator.is_paused());
    assert!(!wake_rx.has_changed().unwrap());

    // Just before 2 s: no extra read. At literal 2 s: exactly 1 poll read, still paused.
    clock.advance(Duration::from_secs(2) - Duration::from_millis(1));
    assert!(futures_util::poll!(&mut watcher).is_pending());
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    clock.advance(Duration::from_millis(1));
    assert!(futures_util::poll!(&mut watcher).is_pending());
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    assert!(coordinator.is_paused());

    // Writing u3 during pause wakes on the next literal 2 s tick and returns to Active with 0 reads.
    std::fs::write(&marker_path, u3.to_string()).unwrap();
    clock.advance(Duration::from_secs(2));
    assert!(futures_util::poll!(&mut watcher).is_pending());
    assert_eq!(reads.load(Ordering::SeqCst), 3);
    assert_eq!(coordinator.status(), LoginPauseStatus::Active);
    assert!(wake_rx.has_changed().unwrap());
    assert_eq!(*wake_rx.borrow_and_update(), 1);

    // Active again: 0 additional file reads over 60 s.
    clock.advance(Duration::from_secs(60));
    assert!(futures_util::poll!(&mut watcher).is_pending());
    assert_eq!(reads.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn watcher_wakes_immediately_on_pause_entry_when_marker_changed_during_failing_mint() {
    let dir = tempfile::tempdir().unwrap();
    let marker_path = dir.path().join(PERSON_LOGIN_READY_FILENAME);
    let u1 = fresh_id(1_796_691_000_000);
    let u2 = fresh_id(1_796_691_005_000);
    // u2 was written after acquire sampled u1 and before pause entry.
    std::fs::write(&marker_path, u2.to_string()).unwrap();

    let clock = ManualLinkClock::at_unix_ms(1_796_691_005_000);
    let coordinator = Arc::new(LoginPauseCoordinator::new());
    let mut wake_rx = coordinator.subscribe_wake();
    let reads = Arc::new(AtomicUsize::new(0));
    let read_counter = reads.clone();
    let path_for_reader = marker_path.clone();

    let mut watcher = Box::pin(watch_person_login_ready_with_reader(
        Arc::new(clock.clone()),
        coordinator.clone(),
        move || {
            read_counter.fetch_add(1, Ordering::SeqCst);
            read_login_ready_marker(&path_for_reader)
        },
    ));
    assert!(futures_util::poll!(&mut watcher).is_pending());
    assert_eq!(reads.load(Ordering::SeqCst), 0);

    let (entered, _) = coordinator.enter_or_advance_pause(clock.now(), Some(u1));
    assert!(entered);

    // Zero clock advance: immediate check detects u2 != u1 and wakes once.
    assert!(futures_util::poll!(&mut watcher).is_pending());
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert_eq!(coordinator.status(), LoginPauseStatus::Active);
    assert!(wake_rx.changed().now_or_never().is_some());
    assert_eq!(*wake_rx.borrow_and_update(), 1);
}
