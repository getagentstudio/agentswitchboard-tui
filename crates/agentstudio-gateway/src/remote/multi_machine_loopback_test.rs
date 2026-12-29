//! Two Macs behind one gateway socket for real: two daemons on loopback QUIC, linked by one
//! `MultiMachineLinkPool`. Time moves only when a story moves it.
use super::loopback_macs::{TwoMacs, focus, newest_page, on_record, on_two_macs, page};
use crate::remote::multi_machine_link_pool::MachineLinkRefusal;
use agentstudio_gateway_core::ports::diagnostic_sink::GatewayDiagnostic;
use agentstudio_link_quiche::DaemonCommand;
use serde_json::json;
use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::sync::mpsc;

const fn seconds(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

/// Long enough that no story here refreshes one.
const LONG: Duration = seconds(300);

#[tokio::test]
async fn each_call_on_one_socket_reaches_the_mac_that_owns_it_and_no_other() {
    on_two_macs([LONG, LONG], async |scene| {
        let [first, second] = &scene.macs;
        let (pages, searches, prompts) = tokio::join!(
            async { tokio::join!(scene.page(0), scene.page(1)) },
            async { tokio::join!(scene.search(0), scene.search(1)) },
            async { tokio::join!(scene.prompt(0), scene.prompt(1)) },
        );
        let read = (200, json!("ok"));
        assert_eq!(pages, (read.clone(), read.clone()));
        assert_eq!(searches, ((200, json!([])), (200, json!([]))));
        // Each prompt came back with the receipt of its own Mac's Router.
        assert_eq!(prompts, (on_record(0), on_record(1)));
        assert_eq!(first.taken(), ["command", "page", "search"]);
        assert_eq!(second.taken(), ["command", "page", "search"]);

        // Machine 2 is listed and has no link. Machine 3 is one no scope names.
        assert_eq!(scene.page(2).await, (200, json!("unavailable")));
        assert_eq!(scene.search(2).await, (200, json!("unavailable")));
        assert_eq!(scene.page(3).await.0, 403);
        assert_eq!(scene.search(3).await.0, 403);

        // The same session on the other Mac is asked for by its own endpoint alone.
        assert_eq!(scene.page(1).await, read);
        assert_eq!(first.taken(), [""; 0]);
        assert_eq!(second.taken(), ["page"]);
    })
    .await;
}

#[tokio::test]
async fn the_newest_switch_wins_across_macs_and_a_late_one_reaches_neither() {
    on_two_macs([LONG, LONG], async |scene| {
        let accepted = |number| json!({ "accepted": true, "currentSwitchNumber": number });
        assert_eq!(focus(&scene.socket, 0, 1).await, accepted(1));
        assert_eq!(focus(&scene.socket, 1, 2).await, accepted(2));

        let late = focus(&scene.socket, 0, 2).await;

        assert_eq!(late, json!({ "accepted": false, "currentSwitchNumber": 2 }));
        // A page carries its link's own newest switch, so each daemon has applied it by now.
        assert_eq!(scene.page(0).await, (200, json!("ok")));
        assert_eq!(scene.page(1).await, (200, json!("ok")));
        let applied = scene
            .macs
            .each_ref()
            .map(|mac| mac.daemon.stats().applied_switch);
        assert_eq!(applied, [Some(1), Some(2)]);
    })
    .await;
}

#[tokio::test]
async fn one_mac_going_away_leaves_the_others_waiting_read_alone() {
    on_two_macs([LONG, LONG], async |mut scene| {
        let (held, mut waiting) = mpsc::unbounded_channel();
        scene.macs[0].router.lock().unwrap().hold_pages = Some(held);
        let [first, second] = &mut scene.macs;
        let reading = page(&scene.socket, 0);
        tokio::pin!(reading);
        let read = tokio::select! {
            early = &mut reading => panic!("the held page answered: {early:?}"),
            read = waiting.recv() => read.unwrap(),
        };

        second.stop_daemon().await;

        let away = page(&scene.socket, 1).await;
        assert_eq!(away, (200, json!("unavailable")));
        first.router.lock().unwrap().hold_pages = None;
        first.daemon.send(DaemonCommand::AnswerPage {
            read,
            page: newest_page(),
        });
        assert_eq!(reading.await, (200, json!("ok")));
    })
    .await;
}

fn tickets_accepted(scene: &TwoMacs) -> [u64; 2] {
    scene
        .macs
        .each_ref()
        .map(|mac| mac.daemon.stats().tickets_accepted)
}

/// Machine 1's ticket lasts a minute, so its next is due a quarter of that before the end.
#[tokio::test]
async fn a_mac_whose_ticket_runs_out_gets_the_next_one_and_the_other_is_not_asked_for() {
    on_two_macs([LONG, seconds(60)], async |scene| {
        scene.clock.advance(seconds(44));
        scene.assert_serves(1).await;
        assert_eq!(scene.macs[1].desk.issued_after(), [seconds(0)]);

        scene.clock.advance(seconds(1));
        scene
            .read_until(1, |_| tickets_accepted(&scene) == [1, 2])
            .await;

        assert_eq!(scene.macs[1].desk.issued_after(), [seconds(0), seconds(45)]);
        assert_eq!(scene.macs[0].desk.issued_after(), [seconds(0)]);
        // The first ticket is over: only the second still opens machine 1.
        scene.clock.advance(seconds(20));
        scene.assert_serves(0).await;
        scene.assert_serves(1).await;
        assert_eq!(tickets_accepted(&scene), [1, 2]);
    })
    .await;
}

#[tokio::test]
async fn a_mac_that_went_away_fails_alone_and_comes_back_on_its_own() {
    on_two_macs([LONG, LONG], async |mut scene| {
        // Dialing an address nobody listens on fails only after seconds of real time, so the
        // redial made at once is refused at Central instead.
        scene.macs[1].desk.closed.store(true, Ordering::Relaxed);
        scene.macs[1].stop_daemon().await;
        scene.assert_away(1).await;
        scene.assert_serves(0).await;

        assert!(matches!(
            scene.told.recv().await,
            Some(GatewayDiagnostic::TicketRefused(_))
        ));
        scene.macs[1].restart_daemon().await;
        scene.macs[1].desk.closed.store(false, Ordering::Relaxed);
        // Back, and not dialed again before the retry is due.
        scene.clock.advance(Duration::from_millis(999));
        scene.assert_away(1).await;
        scene.clock.advance(Duration::from_millis(1));
        assert!(matches!(
            scene.told.recv().await,
            Some(GatewayDiagnostic::Reconnected(_))
        ));
        scene
            .read_until(1, |answer| *answer == (200, json!("ok")))
            .await;

        // No prompt made while it was away was kept for its return.
        scene.assert_serves(1).await;
        assert_eq!(scene.macs[1].desk.issued_after(), [seconds(0), seconds(1)]);
        scene.assert_serves(0).await;
        assert_eq!(scene.macs[0].desk.issued_after(), [seconds(0)]);
        assert_eq!(tickets_accepted(&scene), [1, 1]);
        assert!(scene.told.try_recv().is_err());
    })
    .await;
}

#[tokio::test]
async fn a_withdrawn_mac_is_left_and_never_dialed_or_ticketed_again() {
    on_two_macs([LONG, seconds(60)], async |mut scene| {
        scene
            .pool
            .withdraw_machine(&scene.macs[1].tickets().machine_id);

        scene.assert_away(1).await;
        scene
            .read_until(0, |_| {
                let told = scene.macs[1].daemon.stats().last_peer_close_code;
                told.is_some()
            })
            .await;
        // Past its refresh, its ticket's end and every retry a lost link would make.
        scene.clock.advance(seconds(100));
        scene.assert_serves(0).await;
        scene.assert_away(1).await;
        assert_eq!(scene.macs[1].desk.issued_after(), [seconds(0)]);
        assert_eq!(tickets_accepted(&scene), [1, 1]);
        assert!(scene.told.try_recv().is_err());
    })
    .await;
}

#[tokio::test]
async fn a_failed_connect_changes_nothing_and_a_new_one_takes_the_old_links_place() {
    on_two_macs([LONG, LONG], async |scene| {
        let [first, second] = &scene.macs;
        // Machine 0's desk issues no ticket for machine 1.
        let other_desk = first.desk.person_link();
        let refused = scene
            .pool
            .connect_machine(other_desk, second.tickets())
            .await;
        assert!(matches!(refused, Err(MachineLinkRefusal::NoTicket(_))));
        scene.assert_serves(1).await;

        let client = second.desk.person_link();
        scene
            .pool
            .connect_machine(client.clone(), second.tickets())
            .await
            .unwrap();

        // The old link was left, and the new one serves.
        scene
            .read_until(1, |_| second.daemon.stats().last_peer_close_code.is_some())
            .await;
        scene.assert_serves(1).await;
        assert_eq!(second.desk.issued_after().len(), 2);
        assert_eq!(first.desk.issued_after().len(), 1);
        assert!(Arc::strong_count(&client) > 1);
        scene.pool.withdraw_machine(&second.tickets().machine_id);
        scene.assert_serves(0).await;
        assert_eq!(
            Arc::strong_count(&client),
            1,
            "a task still holds its Person-Link"
        );
    })
    .await;
}

/// The server keeps its own clone of the router, so it outlives the pool.
#[tokio::test]
async fn a_dropped_pool_leaves_its_macs_unavailable_and_their_switch_to_a_successor() {
    on_two_macs([LONG, LONG], async |mut scene| {
        let accepted = |number| json!({ "accepted": true, "currentSwitchNumber": number });
        assert_eq!(focus(&scene.socket, 0, 1).await, accepted(1));

        let successor = scene.successor_pool();
        drop(std::mem::replace(&mut scene.pool, successor));

        scene.assert_away(0).await;
        scene.assert_away(1).await;
        let away = focus(&scene.socket, 1, 2).await;
        assert_eq!(away["kind"], "unavailable", "{away}");
        let mac = &scene.macs[1];
        scene
            .pool
            .connect_machine(mac.desk.person_link(), mac.tickets())
            .await
            .unwrap();
        assert_eq!(focus(&scene.socket, 1, 2).await, accepted(2));
        scene.assert_serves(1).await;
        scene.assert_away(0).await;
    })
    .await;
}

#[tokio::test]
async fn a_replaced_pool_never_takes_away_its_successors_links() {
    on_two_macs([LONG, LONG], async |mut scene| {
        let successor = scene.successor_pool();
        let old = std::mem::replace(&mut scene.pool, successor);
        for mac in &scene.macs {
            scene
                .pool
                .connect_machine(mac.desk.person_link(), mac.tickets())
                .await
                .unwrap();
        }

        old.withdraw_machine(&scene.macs[0].tickets().machine_id);
        scene.assert_serves(0).await;
        drop(old);
        scene.assert_serves(0).await;
        // Its connection is over by now, and the successor's is not.
        scene
            .read_until(1, |_| {
                let told = scene.macs[1].daemon.stats().last_peer_close_code;
                told.is_some()
            })
            .await;
        scene.assert_serves(1).await;
    })
    .await;
}

#[path = "ticket_retry_test.rs"]
mod ticket_retry;
