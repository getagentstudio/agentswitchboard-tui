#![expect(clippy::disallowed_methods, reason = "T-0368")]
//! V6 for pages: a version the daemon does not serve, named endings, cuts,
//! an unreachable or silent daemon, and cancels and switches delayed behind
//! other data each end as the rules say, and no page is lost or shown twice.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agentstudio_link_quiche::{
    GatewayCommand, GatewayHandle, GatewayOutput, NegativeControls, TokioLinkClock,
    UNREAD_UNIX_ORIGIN_MS,
};
use agentstudio_link_wire::wire_limits::PAGE_DEADLINE;
use agentstudio_link_wire::{
    ControlRefusal, EventNumber, PageEnd, PageFailureReason, PageRefusalReason, RequestId,
    RouterFrame, ScreenFocus, SwitchNumber, WireVersion,
};

use crate::turmoil_harness::{
    ScriptedRouter, collect_live, dial, hello, next, page, page_frame, page_with_focus, screen,
    session, simulation, start_daemon, wait_for_read, write_events,
};

#[test]
fn turmoil_link_a_version_the_daemon_does_not_serve_is_refused_with_no_source_read() {
    let mut sim = simulation();
    let router = Arc::new(Mutex::new(ScriptedRouter::default()));
    start_daemon(&mut sim, router.clone());
    sim.client("gateway", async move {
        let (gateway, mut outputs) = GatewayHandle::new(
            Arc::new(TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS)),
            NegativeControls::none(),
        );
        gateway.set_wire_version(WireVersion(9));
        dial(&gateway).await;
        let refusal = next(
            &mut outputs,
            Duration::from_secs(5),
            |output| match output {
                GatewayOutput::ControlRefused(refusal) => Some(*refusal),
                _ => None,
            },
        )
        .await;
        assert_eq!(
            refusal,
            Some(ControlRefusal::UnsupportedVersion {
                offered: 9,
                served: agentstudio_link_wire::CURRENT_WIRE_VERSION.0
            })
        );
        gateway.send(GatewayCommand::RequestPage(page(1, "a")));
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(
            router.lock().unwrap().reads.is_empty(),
            "the source saw no read at all"
        );
        assert!(gateway.stats().publications.is_empty());
        Ok(())
    });
    sim.run().unwrap();
}

#[test]
fn turmoil_link_refused_and_expired_pages_end_named_and_nothing_is_handed_on() {
    let mut sim = simulation();
    let mut scripted = ScriptedRouter::default();
    scripted.endings.insert(
        "refused".to_owned(),
        PageEnd::Refused {
            reason: PageRefusalReason::NotAdmitted,
        },
    );
    scripted
        .endings
        .insert("expired".to_owned(), PageEnd::Expired);
    let router = Arc::new(Mutex::new(scripted));
    start_daemon(&mut sim, router);
    sim.client("gateway", async move {
        let (gateway, mut outputs) = GatewayHandle::new(
            Arc::new(TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS)),
            NegativeControls::none(),
        );
        dial(&gateway).await;
        hello(&mut outputs).await;
        gateway.send(GatewayCommand::RequestPage(page(1, "refused")));
        gateway.send(GatewayCommand::RequestPage(page(2, "expired")));
        let mut endings = BTreeMap::new();
        while endings.len() < 2 {
            let (request, end) = next(
                &mut outputs,
                Duration::from_secs(5),
                |output| match output {
                    GatewayOutput::PageEnded { request, end } => Some((*request, end.clone())),
                    _ => None,
                },
            )
            .await
            .expect("each request ends with its named ending");
            endings.insert(request, end);
        }
        assert_eq!(
            endings[&RequestId(1)],
            PageEnd::Refused {
                reason: PageRefusalReason::NotAdmitted
            }
        );
        assert_eq!(
            endings[&RequestId(2)],
            PageEnd::Expired,
            "expired is not refused"
        );
        assert!(gateway.stats().publications.is_empty(), "zero publication");
        Ok(())
    });
    sim.run().unwrap();
}

#[test]
fn turmoil_link_a_cut_with_half_a_page_in_shows_nothing_then_the_page_once_after_the_heal() {
    let mut sim = simulation();
    let router = Arc::new(Mutex::new(ScriptedRouter::default()));
    start_daemon(&mut sim, router);
    sim.client("gateway", async move {
        let (gateway, mut outputs) =
            GatewayHandle::new(Arc::new(TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS)), NegativeControls::none());
        let first = dial(&gateway).await;
        hello(&mut outputs).await;
        // The page's bytes reach the gateway but are not yet read whole.
        gateway.send(GatewayCommand::PausePageReading(RequestId(1)));
        gateway.send(GatewayCommand::RequestPage(page(1, "a")));
        tokio::time::sleep(Duration::from_millis(200)).await;
        turmoil::partition("gateway", "daemon");
        // The gateway notices the silence and abandons the connection.
        gateway.send(GatewayCommand::AbandonConnection);
        assert!(
            next(&mut outputs, Duration::from_secs(5), |output| {
                matches!(output, GatewayOutput::ConnectionLost { connection } if *connection == first)
                    .then_some(())
            })
            .await
            .is_some()
        );
        assert!(gateway.stats().publications.is_empty(), "nothing of it shown");
        tokio::time::sleep(Duration::from_secs(1)).await;
        turmoil::repair("gateway", "daemon");
        gateway.send(GatewayCommand::ResumePageReading(RequestId(1)));
        let second = dial(&gateway).await;
        let published = next(&mut outputs, Duration::from_secs(10), |output| match output {
            GatewayOutput::PagePublished {
                request,
                connection,
                page,
            } if *request == RequestId(1) => Some((*connection, page.items.clone())),
            _ => None,
        })
        .await
        .expect("asked again on the next connection and handed on");
        assert_eq!(published.0, second);
        let expected: Vec<RouterFrame> = (0..3).map(|index| page_frame(1, index, None)).collect();
        assert_eq!(published.1, expected, "equal to what the source wrote");
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(gateway.stats().publications.get(&RequestId(1)), Some(&1));
        Ok(())
    });
    sim.run().unwrap();
}

#[test]
fn turmoil_link_an_unreachable_daemon_fails_every_open_request_at_its_deadline() {
    let mut sim = simulation();
    let router = Arc::new(Mutex::new(ScriptedRouter::default()));
    start_daemon(&mut sim, router);
    sim.client("gateway", async move {
        let (gateway, mut outputs) = GatewayHandle::new(
            Arc::new(TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS)),
            NegativeControls::none(),
        );
        dial(&gateway).await;
        hello(&mut outputs).await;
        turmoil::partition("gateway", "daemon");
        gateway.send(GatewayCommand::RequestPage(page(1, "a")));
        gateway.send(GatewayCommand::RequestPage(page(2, "a")));
        let mut failed = Vec::new();
        while failed.len() < 2 {
            let ended = next(
                &mut outputs,
                Duration::from_secs(40),
                |output| match output {
                    GatewayOutput::PageEnded {
                        request,
                        end:
                            PageEnd::Failed {
                                reason: PageFailureReason::DeadlinePassed,
                            },
                    } => Some(*request),
                    _ => None,
                },
            )
            .await
            .expect("no request is left pending past its deadline");
            failed.push(ended);
        }
        failed.sort();
        assert_eq!(failed, vec![RequestId(1), RequestId(2)]);
        Ok(())
    });
    sim.run().unwrap();
}

/// A cancel delayed one second behind the page's data: the page is never
/// handed on, and the source sees its read cancelled within the release
/// time once the cancel arrives.
#[test]
fn turmoil_link_a_cancel_delayed_behind_the_pages_data_shows_nothing_and_releases_the_read() {
    let mut sim = simulation();
    let router = Arc::new(Mutex::new(ScriptedRouter {
        page_items: Some(20),
        item_bytes: Some(10_000),
        ..ScriptedRouter::default()
    }));
    start_daemon(&mut sim, router.clone());
    sim.client("gateway", async move {
        let (gateway, mut outputs) = GatewayHandle::new(
            Arc::new(TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS)),
            NegativeControls::none(),
        );
        dial(&gateway).await;
        hello(&mut outputs).await;
        gateway.send(GatewayCommand::PausePageReading(RequestId(1)));
        gateway.send(GatewayCommand::RequestPage(page(1, "a")));
        wait_for_read(&router, RequestId(1)).await;
        // The daemon fills the stream's credit and waits: the read is open
        // and the page's data sits at the gateway.
        tokio::time::sleep(Duration::from_millis(200)).await;
        // Everything the gateway sends from now on waits one second behind
        // the page's data: the cancel is delayed, not lost.
        turmoil::hold("gateway", "daemon");
        gateway.send(GatewayCommand::CancelPage(RequestId(1)));
        // The page's data is all here; the screen would read it now.
        gateway.send(GatewayCommand::ResumePageReading(RequestId(1)));
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(
            router.lock().unwrap().cancelled.is_empty(),
            "the cancel is still held: the source has seen nothing of it"
        );
        turmoil::release("gateway", "daemon");
        let released = tokio::time::Instant::now();
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(
            gateway.stats().publications.is_empty(),
            "a cancelled page is never handed on"
        );
        let cancelled = router.lock().unwrap().cancelled.clone();
        let at = cancelled
            .iter()
            .find(|(request, _)| *request == RequestId(1))
            .map(|(_, at)| *at)
            .expect("the scripted source saw its read cancelled");
        let after_release = at
            .checked_duration_since(released)
            .expect("the source saw the cancel only once the hold was released");
        assert!(
            after_release <= agentstudio_link_wire::wire_limits::RELEASE_TIME,
            "the read was released {after_release:?} after the delayed cancel arrived"
        );
        println!("delayed cancel: source released the read {after_release:?} after the hold");
        let ended = next(
            &mut outputs,
            Duration::from_secs(1),
            |output| match output {
                GatewayOutput::PageEnded { request, end } if *request == RequestId(1) => {
                    Some(end.clone())
                }
                _ => None,
            },
        )
        .await;
        assert_eq!(ended, Some(PageEnd::Cancelled));
        Ok(())
    });
    sim.run().unwrap();
}

/// The new session's page request arrives before its switch message: the
/// daemon applies the switch from the request and offers the new session
/// first from that moment. The old session's page is 500 KB (inside a
/// page's room) and in flight; the new one is 30 KB, inside one stream
/// window, so it is never held by its own credit and the offer order alone
/// decides what lands first.
#[test]
fn turmoil_link_a_switch_delayed_behind_the_new_sessions_request_still_puts_it_first() {
    let mut sim = simulation();
    let router = Arc::new(Mutex::new(ScriptedRouter {
        page_items: Some(50),
        item_bytes: Some(10_000),
        page_items_for: BTreeMap::from([("b".to_owned(), 3)]),
        ..ScriptedRouter::default()
    }));
    let daemon = start_daemon(&mut sim, router.clone());
    sim.client("gateway", async move {
        let (gateway, mut outputs) = GatewayHandle::new(
            Arc::new(TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS)),
            NegativeControls::none(),
        );
        dial(&gateway).await;
        hello(&mut outputs).await;
        gateway.send(GatewayCommand::RequestPage(page(1, "a")));
        wait_for_read(&router, RequestId(1)).await;
        let switched = ScreenFocus {
            switch_number: SwitchNumber(2),
            session: session("b"),
        };
        // The request names the new switch; the switch message comes later.
        gateway.send(GatewayCommand::RequestPage(page_with_focus(
            2,
            "b",
            switched.clone(),
        )));
        wait_for_read(&router, RequestId(2)).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        // Read before the switch message is sent: the request alone moved
        // the daemon to the new session, and from its arrival nothing of
        // the old page was written until the new page was all written.
        let before_switch = daemon.stats();
        assert_eq!(
            before_switch.applied_switch,
            Some(2),
            "the request's switch number is applied before the switch message"
        );
        let order = before_switch.offered_order;
        let new_written: usize = order
            .iter()
            .filter(|write| write.on_screen)
            .map(|write| write.bytes)
            .sum();
        let last_new = order.iter().rposition(|write| write.on_screen);
        assert!(
            new_written > 30_000,
            "the new page was written before the switch message: {order:?}"
        );
        assert!(
            last_new.is_some_and(|last| order[..last].iter().all(|write| write.on_screen)),
            "no old-page write came before the new page's last: {order:?}"
        );
        gateway.send(GatewayCommand::Switch(switched));
        let first = next(
            &mut outputs,
            Duration::from_secs(30),
            |output| match output {
                GatewayOutput::PagePublished { request, .. } => Some(*request),
                _ => None,
            },
        )
        .await;
        assert_eq!(
            first,
            Some(RequestId(2)),
            "the new session's page lands first"
        );
        Ok(())
    });
    sim.run().unwrap();
}

/// The daemon takes two requests and goes silent on both while the
/// connection stays up (live text still crosses it). The gateway gives the
/// connection up: one request is asked again on the next connection and
/// answered there, once; the other stays silent and fails at its own
/// deadline, counted from when the screen asked, across both attempts.
#[test]
fn turmoil_link_a_daemon_silent_after_taking_requests_asks_again_or_fails_at_the_deadline() {
    let mut sim = simulation();
    let mut scripted = ScriptedRouter::default();
    scripted.silent_reads.insert("quiet-once".to_owned(), 1);
    scripted.silent_reads.insert("quiet".to_owned(), u32::MAX);
    let router = Arc::new(Mutex::new(scripted));
    let daemon = start_daemon(&mut sim, router.clone());
    sim.client("gateway", async move {
        let (gateway, mut outputs) = GatewayHandle::new(
            Arc::new(TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS)),
            NegativeControls::none(),
        );
        dial(&gateway).await;
        hello(&mut outputs).await;
        gateway.send(GatewayCommand::OpenFollow {
            session: session("a"),
            after: EventNumber(0),
            focus: screen(),
        });
        let asked = tokio::time::Instant::now();
        gateway.send(GatewayCommand::RequestPage(page(1, "quiet-once")));
        gateway.send(GatewayCommand::RequestPage(page(2, "quiet")));
        wait_for_read(&router, RequestId(1)).await;
        wait_for_read(&router, RequestId(2)).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        // The connection is up: live text crosses it while the daemon says
        // nothing on either request.
        write_events(&router, &daemon, 1..=3, true);
        let mut handed = Vec::new();
        collect_live(&mut outputs, &mut handed, 3).await;
        assert_eq!(handed, vec![1, 2, 3]);
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(
            gateway.stats().publications.is_empty(),
            "nothing of a silent request is shown"
        );
        // The gateway gives the silent connection up and dials again.
        gateway.send(GatewayCommand::AbandonConnection);
        assert!(
            next(&mut outputs, Duration::from_secs(5), |output| {
                matches!(output, GatewayOutput::ConnectionLost { .. }).then_some(())
            })
            .await
            .is_some()
        );
        let second = dial(&gateway).await;
        let published = next(
            &mut outputs,
            Duration::from_secs(10),
            |output| match output {
                GatewayOutput::PagePublished {
                    request,
                    connection,
                    page,
                } if *request == RequestId(1) => Some((*connection, page.items.clone())),
                _ => None,
            },
        )
        .await
        .expect("the request is made again on the new connection and answered");
        assert_eq!(published.0, second);
        let expected: Vec<RouterFrame> = (0..3).map(|index| page_frame(1, index, None)).collect();
        assert_eq!(published.1, expected, "equal to what the source wrote");
        let ended = next(
            &mut outputs,
            Duration::from_secs(40),
            |output| match output {
                GatewayOutput::PageEnded { request, end } if *request == RequestId(2) => {
                    Some(end.clone())
                }
                _ => None,
            },
        )
        .await;
        let waited = asked.elapsed();
        assert_eq!(
            ended,
            Some(PageEnd::Failed {
                reason: PageFailureReason::DeadlinePassed
            }),
            "the request that stays silent fails by its time limit"
        );
        assert!(
            waited >= PAGE_DEADLINE && waited < PAGE_DEADLINE + Duration::from_secs(1),
            "it fails at the deadline counted from the ask, across attempts: {waited:?}"
        );
        let reads = router.lock().unwrap().reads.clone();
        let count = |id| reads.iter().filter(|read| **read == RequestId(id)).count();
        assert_eq!(count(1), 2, "asked again on the new connection");
        assert_eq!(count(2), 2, "asked again, still silent");
        let publications = gateway.stats().publications;
        assert_eq!(publications.get(&RequestId(1)), Some(&1));
        assert_eq!(publications.get(&RequestId(2)), None);
        Ok(())
    });
    sim.run().unwrap();
}

#[test]
fn legacy_hello_serves_reads_and_blocks_new_tools() {
    use agentstudio_link_wire::{PageQuery, RouterCallArguments, RouterReadTool};
    let mut sim = simulation();
    let router = Arc::new(Mutex::new(ScriptedRouter::default()));
    start_daemon(&mut sim, router.clone());
    sim.client("gateway", async move {
        let (gateway, mut outputs) = GatewayHandle::new(
            Arc::new(TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS)),
            NegativeControls::none(),
        );
        gateway.set_wire_version(WireVersion(1));
        dial(&gateway).await;
        hello(&mut outputs).await;
        let mut blocked = page(1, "a");
        blocked.query = PageQuery::RouterCall {
            tool: RouterReadTool::Capabilities,
            arguments: RouterCallArguments::new(b"{}".to_vec()).unwrap(),
        };
        gateway.send(GatewayCommand::RequestPage(blocked));
        assert_eq!(
            next(&mut outputs, Duration::from_secs(5), |o| match o {
                GatewayOutput::PageEnded {
                    request: RequestId(1),
                    end,
                } => Some(end.clone()),
                _ => None,
            })
            .await,
            Some(PageEnd::Refused {
                reason: PageRefusalReason::BadRequest
            })
        );
        assert!(router.lock().unwrap().reads.is_empty());
        gateway.send(GatewayCommand::RequestPage(page(2, "a")));
        assert!(
            next(&mut outputs, Duration::from_secs(5), |o| match o {
                GatewayOutput::PagePublished {
                    request: RequestId(2),
                    ..
                } => Some(()),
                _ => None,
            })
            .await
            .is_some()
        );
        assert_eq!(router.lock().unwrap().reads.len(), 1);
        Ok(())
    });
    sim.run().unwrap();
}
