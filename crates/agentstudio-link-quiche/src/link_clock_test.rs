use std::time::Duration;

use futures_util::FutureExt as _;

use super::*;

#[test]
fn a_manual_clock_moves_both_readings_only_when_advanced() {
    let clock = ManualLinkClock::at_unix_ms(1_796_691_600_000);

    let before = (clock.now(), clock.now_unix_ms());
    clock.advance(Duration::from_millis(250));

    assert_eq!(before, (LinkInstant::from_millis(0), 1_796_691_600_000));
    assert_eq!(clock.now(), LinkInstant::from_millis(250));
    assert_eq!(clock.now_unix_ms(), 1_796_691_600_250);
}

#[test]
fn a_wait_on_a_manual_clock_ends_only_once_an_advance_reaches_it() {
    let clock = ManualLinkClock::at_unix_ms(0);
    let mut wait = clock.sleep_until(LinkInstant::from_millis(100));

    let before = (&mut wait).now_or_never();
    clock.advance(Duration::from_millis(99));
    let short = (&mut wait).now_or_never();
    clock.advance(Duration::from_millis(1));
    let reached = (&mut wait).now_or_never();

    assert_eq!(before, None);
    assert_eq!(short, None);
    assert_eq!(reached, Some(()));
}

#[test]
fn the_instant_a_utc_time_falls_at_is_read_on_the_same_clock() {
    let clock = ManualLinkClock::at_unix_ms(10_000);
    clock.advance(Duration::from_millis(40));

    assert_eq!(
        instant_at_unix_ms(&clock, 10_540),
        LinkInstant::from_millis(540)
    );
    assert_eq!(
        instant_at_unix_ms(&clock, 9_000),
        LinkInstant::from_millis(40)
    );
}
