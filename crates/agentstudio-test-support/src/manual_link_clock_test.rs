use super::ManualLinkClock;
use agentstudio_link_core::LinkClock;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Wake, Waker},
    time::Duration,
};
#[derive(Default)]
struct WakeCount(AtomicUsize);
impl Wake for WakeCount {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
#[test]
fn only_due_live_waiters_wake_once_using_their_latest_waker() {
    let clock = ManualLinkClock::new();
    let first = Arc::new(WakeCount::default());
    let second = Arc::new(WakeCount::default());
    let a = Waker::from(first.clone());
    let b = Waker::from(second.clone());
    let mut cx = Context::from_waker(&a);
    let mut other = Context::from_waker(&b);
    let tick = Duration::from_millis(10);
    let deadline = clock.now().after(tick);
    let mut early = clock.sleep_until(deadline);
    let mut late = clock.sleep_until(deadline.after(tick));
    let mut cancelled = clock.sleep_until(deadline);
    assert!(early.as_mut().poll(&mut cx).is_pending());
    assert!(early.as_mut().poll(&mut other).is_pending());
    assert!(late.as_mut().poll(&mut cx).is_pending());
    assert!(cancelled.as_mut().poll(&mut cx).is_pending());
    drop(cancelled);
    clock.clone().advance(tick);
    assert_eq!(clock.now_unix_ms(), 10);
    assert_eq!(second.0.load(Ordering::SeqCst), 1);
    assert_eq!(first.0.load(Ordering::SeqCst), 0);
    assert!(early.as_mut().poll(&mut other).is_ready());
    assert!(late.as_mut().poll(&mut cx).is_pending());
    clock.advance(tick);
    assert_eq!(first.0.load(Ordering::SeqCst), 1);
    assert_eq!(second.0.load(Ordering::SeqCst), 1);
    assert!(late.as_mut().poll(&mut cx).is_ready());
    assert!(
        clock
            .sleep_until(deadline)
            .as_mut()
            .poll(&mut cx)
            .is_ready()
    );
}
