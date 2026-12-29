//! A live QUIC connection outlasts the daemon's authority feed.
use super::*;
use agentstudio_link_wire::TicketRefusalReason;

async fn round_trips(scene: &TwoMacs) {
    // Drain the control answer on the same connection before advancing time.
    for _ in 0..4 {
        let _ = scene.page(1).await;
    }
    assert!(scene.macs[1].taken().iter().all(|name| *name == "page"));
}

async fn outage(seconds_away: u64, lifetime: u64, refused: usize) {
    on_two_macs([LONG, seconds(lifetime)], async |scene| {
        let mac = &scene.macs[1];
        let epoch = mac.authority.fence().feed_epoch;
        mac.authority.update_fence(|state| state.feed_epoch = None);
        scene.clock.advance(seconds(seconds_away));
        scene
            .read_until(1, |_| mac.daemon.stats().tickets_refused == 1)
            .await;
        round_trips(&scene).await;
        let mut elapsed = 0;
        for (index, delay) in [1, 2, 4, 8, 15, 15].into_iter().take(refused).enumerate() {
            let before = mac.daemon.stats();
            assert_eq!(
                before.last_ticket_refusal,
                Some(TicketRefusalReason::AuthorityUnavailable)
            );
            assert_eq!(before.tickets_refused, u64::try_from(index + 1).unwrap());
            let last = index + 1 == refused;
            if last {
                // The last presentation missed the feed by one millisecond.
                scene.clock.advance(Duration::from_millis(1));
                mac.authority.update_fence(|state| state.feed_epoch = epoch);
            }
            let tick = Duration::from_millis(1);
            scene
                .clock
                .advance(seconds(delay) - if last { tick * 2 } else { tick });
            round_trips(&scene).await;
            assert_eq!(mac.daemon.stats().tickets_accepted, 1);
            assert_eq!(mac.daemon.stats().tickets_refused, before.tickets_refused);
            scene.clock.advance(tick);
            elapsed += delay;
            round_trips(&scene).await;
            if last {
                assert_eq!(
                    mac.daemon.stats().tickets_accepted,
                    2,
                    "no renewal at +{elapsed}s"
                );
                assert!(delay <= 15);
                scene.assert_serves(1).await;
            }
        }
        let mut expected = vec![seconds(0), seconds(seconds_away)];
        if elapsed >= lifetime {
            expected.push(seconds(seconds_away + elapsed));
        }
        assert_eq!(mac.desk.issued_after(), expected);
    })
    .await;
}

#[tokio::test]
async fn one_minute_then_ready_one_ms_late() {
    outage(60, 80, 1).await;
}
#[tokio::test]
async fn five_minutes_then_three_refusals() {
    outage(300, 90, 3).await;
}
#[tokio::test]
async fn expires_while_waiting_for_authority() {
    outage(60, 6, 3).await;
}
#[tokio::test]
async fn long_wait_caps_each_interval_at_fifteen_seconds() {
    outage(300, 120, 6).await;
}

#[tokio::test]
async fn revoked_ticket_does_not_take_the_transient_retry_path() {
    on_two_macs([LONG, seconds(80)], async |scene| {
        let mac = &scene.macs[1];
        mac.authority
            .update_fence(|state| state.organization_revision = Some(2));
        scene.clock.advance(seconds(60));
        scene
            .read_until(1, |_| mac.daemon.stats().tickets_refused == 1)
            .await;
        round_trips(&scene).await;
        assert_eq!(
            mac.daemon.stats().last_ticket_refusal,
            Some(TicketRefusalReason::RevokedOrStaleFence)
        );
        scene.clock.advance(seconds(30));
        round_trips(&scene).await;
        assert_eq!(mac.daemon.stats().tickets_refused, 1);
        assert_eq!(mac.daemon.stats().tickets_accepted, 1);
        assert_eq!(mac.desk.issued_after(), [seconds(0), seconds(60)]);
    })
    .await;
}

#[test]
fn generated_authority_history_recovers_within_fifteen_seconds() {
    use agentstudio_test_support::{ReachTracker, campaign_settings};
    use hegel::{Hegel, generators as draw};
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut reached = ReachTracker::new(&["renew", "reuse", "cap"]);
    Hegel::new(|case| {
        let pause = case.draw(draw::integers::<u64>().min_value(60).max_value(300));
        let attempts = case.draw(draw::integers::<usize>().min_value(1).max_value(6));
        let lifetime = case.draw(draw::integers::<u64>().min_value(47).max_value(80));
        runtime.block_on(outage(pause, lifetime, attempts));
        reached.mark("reuse");
        if attempts >= 5 {
            reached.mark("cap");
        }
        let short = case.draw(draw::integers::<u64>().min_value(4).max_value(7));
        runtime.block_on(outage(pause, short, 3));
        reached.mark("renew");
    })
    .settings(campaign_settings("renew after authority outage", 16))
    .run();
    reached.assert_all_reached();
}

#[tokio::test]
async fn two_windows_each_retry_on_their_own_connection() {
    use super::super::{CancellationToken, ObserveArguments, SessionSource, tests::shared_session};
    use futures_util::StreamExt;
    on_two_macs([LONG, seconds(80)], async |mut scene| {
        let request = || ObserveArguments {
            target: shared_session(1),
            timeout_seconds: 600,
            max_events: 100,
            max_bytes: 512 * 1024,
            after_sequence: None,
            epoch: None,
        };
        let router = scene.pool.router();
        let first = router
            .observe(request(), CancellationToken::new())
            .await
            .unwrap();
        let second = router
            .observe(request(), CancellationToken::new())
            .await
            .unwrap();
        let mac = &scene.macs[1];
        assert_eq!(mac.desk.issued_after(), [seconds(0); 2]);
        let epoch = mac.authority.fence().feed_epoch;
        mac.authority.update_fence(|state| state.feed_epoch = None);
        scene.clock.advance(seconds(60));
        let mut unavailable = 0;
        while unavailable < 2 {
            if let GatewayDiagnostic::RefreshRefused(reason) = scene.told.recv().await.unwrap() {
                assert_eq!(reason, "AuthorityUnavailable");
                unavailable += 1;
            }
        }
        mac.authority.update_fence(|state| state.feed_epoch = epoch);
        scene.clock.advance(seconds(1));
        for _ in 0..2 {
            assert!(matches!(
                scene.told.recv().await,
                Some(GatewayDiagnostic::RefreshSent)
            ));
        }
        assert_eq!(
            mac.desk.issued_after(),
            [seconds(0), seconds(0), seconds(60), seconds(60)]
        );
        scene
            .read_until(1, |_| mac.daemon.stats().tickets_accepted == 2)
            .await;
        drop((first, second));
        let mut live = router
            .observe(request(), CancellationToken::new())
            .await
            .unwrap();
        loop {
            use agentstudio_gateway_contract::observation_records::SessionObservation;
            match live.next().await.unwrap() {
                SessionObservation::SnapshotEnd(_) => break,
                SessionObservation::History { .. } => {}
                other => panic!("missing new baseline: {other:?}"),
            }
        }
    })
    .await;
}

#[tokio::test]
async fn rotated_feed_epoch_renews_on_the_first_denied_page_without_waiting_for_expiry() {
    use super::super::loopback_ticket_desk::fixture_id;
    use agentstudio_link_core::AuthorityFeedEpoch;
    on_two_macs([LONG, LONG], async |scene| {
        let mac = &scene.macs[1];
        let prior = mac.authority.fence().feed_epoch;
        mac.authority.update_fence(|fence| fence.feed_epoch = None);
        scene.clock.advance(seconds(1));
        let replacement = AuthorityFeedEpoch::new(fixture_id(41)).unwrap();
        assert_ne!(prior, Some(replacement));
        mac.authority
            .update_fence(|fence| fence.feed_epoch = Some(replacement));
        assert_ne!(scene.page(1).await, (200, json!("ok")));
        scene
            .read_until(1, |reply| reply == &(200, json!("ok")))
            .await;
        assert_eq!(mac.daemon.stats().tickets_accepted, 2);
        assert_eq!(mac.desk.issued_after(), [seconds(0), seconds(1)]);
        assert_eq!(scene.macs[0].desk.issued_after(), [seconds(0)]);
        scene.assert_serves(1).await;
    })
    .await;
}
