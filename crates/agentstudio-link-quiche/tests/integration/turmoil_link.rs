//! V6: delay, cuts and reconnects lose nothing and repeat nothing.
//!
//! The real `GatewayLink` and `DaemonLink` run against each other on a
//! Turmoil simulated network. Only the transport (`MuxTransport`), the
//! Router (a scripted source) and the plugin's witness answers are stand-ins
//! (D17). What the gateway hands on is compared with an independent oracle:
//! the scripted source's own ordered record. Not native QUIC, the Router,
//! admission or the plugin.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agentstudio_link_core::{Coverage, FollowEffect, WitnessAnswer, WitnessVerdict};
use agentstudio_link_quiche::{
    DaemonCommand, DaemonHandle, GatewayCommand, GatewayHandle, GatewayOutput, LinkSide,
    NegativeControls, ScriptedSource, SourceEvent, SourcePage, TokioLinkClock,
};
use agentstudio_link_wire::{
    ConnectionNumber, ControlRefusal, EventNumber, FollowEnd, PageEnd, PageFailureReason,
    PageQuery, PageRange, PageRefusalReason, PageRequest, RequestId, RouterFrame, ScreenFocus,
    SessionRef, SwitchNumber, WireVersion,
};
use tokio::sync::{mpsc, watch};
use turmoil::net::{TcpListener, TcpStream};

use crate::mux_transport::{MuxFrame, MuxTransport, read_frame, write_frames};

const PORT: u16 = 7400;
const TURN: Duration = Duration::from_millis(5);

fn session(name: &str) -> SessionRef {
    SessionRef {
        session_id: name.to_owned(),
        history: 1,
    }
}

fn screen() -> ScreenFocus {
    ScreenFocus {
        switch_number: SwitchNumber(1),
        session: session("a"),
    }
}

fn frame(seed: u64) -> RouterFrame {
    RouterFrame::new(vec![(seed % 251) as u8; 48]).unwrap()
}

fn page(id: u64, name: &str) -> PageRequest {
    PageRequest {
        request_id: RequestId(id),
        session: session(name),
        query: PageQuery::History {
            range: PageRange::Newest { max_items: 20 },
        },
        focus: screen(),
    }
}

fn page_frame(request: u64, index: u64, len: Option<usize>) -> RouterFrame {
    RouterFrame::new(vec![
        ((request * 10 + index) % 251) as u8;
        len.unwrap_or(48)
    ])
    .unwrap()
}

/// The scripted Router; its record is the oracle's source of truth.
#[derive(Default)]
struct ScriptedRouter {
    reads: Vec<RequestId>,
    cancelled: Vec<(RequestId, tokio::time::Instant)>,
    endings: BTreeMap<String, PageEnd>,
    page_items: Option<u64>,
    item_bytes: Option<usize>,
    /// Every live event the session wrote, in order.
    log: Vec<u64>,
}

impl ScriptedSource for ScriptedRouter {
    fn read_page(&mut self, request: &PageRequest) -> SourcePage {
        self.reads.push(request.request_id);
        match self.endings.get(&request.session.session_id) {
            Some(end) => SourcePage::ending(end.clone()),
            None => {
                let count = self.page_items.unwrap_or(3);
                SourcePage::whole(
                    (0..count)
                        .map(|index| page_frame(request.request_id.0, index, self.item_bytes))
                        .collect(),
                    50,
                )
            }
        }
    }

    fn cancel_read(&mut self, request: RequestId) {
        self.cancelled.push((request, tokio::time::Instant::now()));
    }

    fn follow_from(&mut self, _session: &SessionRef, after: EventNumber) -> Vec<SourceEvent> {
        self.log
            .iter()
            .filter(|event| **event > after.0)
            .map(|event| SourceEvent {
                event: EventNumber(*event),
                frame: frame(*event),
            })
            .collect()
    }
}

/// Runs one side over one simulated TCP connection until it is closed or
/// the side retires it.
async fn drive<S: LinkSide>(
    mut side: S,
    socket: TcpStream,
    is_server: bool,
    mut wake: watch::Receiver<u64>,
) {
    let mut transport = MuxTransport::new(is_server);
    let (mut reader, mut writer) = socket.into_split();
    let (frames_in, mut frames) = mpsc::unbounded_channel::<MuxFrame>();
    tokio::spawn(async move {
        while let Ok(frame) = read_frame(&mut reader).await {
            if frames_in.send(frame).is_err() {
                return;
            }
        }
    });
    side.on_established(&mut transport);
    loop {
        tokio::select! {
            received = frames.recv() => match received {
                Some(frame) => {
                    transport.deliver(frame);
                    while let Ok(frame) = frames.try_recv() {
                        transport.deliver(frame);
                    }
                    side.on_packets(&mut transport);
                    side.on_turn(&mut transport, false);
                }
                None => break,
            },
            changed = wake.changed() => {
                if changed.is_err() {
                    // The handle is gone: nobody drives this side any more.
                    break;
                }
                side.on_turn(&mut transport, true);
            }
            () = tokio::time::sleep(TURN) => side.on_turn(&mut transport, true),
        }
        if write_frames(&mut writer, transport.take_outbound())
            .await
            .is_err()
            || !side.wanted()
        {
            break;
        }
    }
    side.on_closed();
}

fn simulation() -> turmoil::Sim<'static> {
    turmoil::Builder::new()
        .simulation_duration(Duration::from_secs(180))
        .tick_duration(Duration::from_millis(1))
        .build()
}

fn start_daemon(
    sim: &mut turmoil::Sim<'static>,
    router: Arc<Mutex<ScriptedRouter>>,
) -> DaemonHandle {
    let daemon = DaemonHandle::new(router, NegativeControls::none());
    let host_daemon = daemon.clone();
    sim.host("daemon", move || {
        let daemon = host_daemon.clone();
        async move {
            let listener = TcpListener::bind(("0.0.0.0", PORT)).await?;
            loop {
                let (socket, _) = listener.accept().await?;
                let (side, wake) = daemon.side();
                tokio::spawn(drive(side, socket, true, wake));
            }
        }
    });
    daemon
}

async fn dial(gateway: &GatewayHandle) -> ConnectionNumber {
    let number = gateway.dial().unwrap();
    let socket = TcpStream::connect(("daemon", PORT)).await.unwrap();
    let (side, wake) = gateway.side_for(number);
    tokio::spawn(drive(side, socket, false, wake));
    number
}

async fn next<T>(
    outputs: &mut mpsc::UnboundedReceiver<GatewayOutput>,
    limit: Duration,
    mut pick: impl FnMut(&GatewayOutput) -> Option<T>,
) -> Option<T> {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        let output = tokio::time::timeout_at(deadline, outputs.recv())
            .await
            .ok()??;
        if let Some(found) = pick(&output) {
            return Some(found);
        }
    }
}

async fn hello(outputs: &mut mpsc::UnboundedReceiver<GatewayOutput>) {
    let accepted = next(outputs, Duration::from_secs(5), |output| {
        matches!(output, GatewayOutput::HelloAccepted { .. }).then_some(())
    })
    .await;
    assert!(accepted.is_some(), "hello accepted");
}

#[test]
fn turmoil_link_a_version_the_daemon_does_not_serve_is_refused_with_no_source_read() {
    let mut sim = simulation();
    let router = Arc::new(Mutex::new(ScriptedRouter::default()));
    start_daemon(&mut sim, router.clone());
    sim.client("gateway", async move {
        let (gateway, mut outputs) = GatewayHandle::new(
            Arc::new(TokioLinkClock::starting_now()),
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
                served: 1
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
            Arc::new(TokioLinkClock::starting_now()),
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
    start_daemon(&mut sim, router.clone());
    sim.client("gateway", async move {
        let (gateway, mut outputs) =
            GatewayHandle::new(Arc::new(TokioLinkClock::starting_now()), NegativeControls::none());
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
            Arc::new(TokioLinkClock::starting_now()),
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

/// The follow resumes only under certified continuation, and after a
/// reconnect only from a new witnessed baseline; events handed on before a
/// cut that were never confirmed are covered by that baseline, each once.
#[test]
fn turmoil_link_follow_continues_certified_then_rebases_after_a_reconnect_each_event_once() {
    let mut sim = simulation();
    let router = Arc::new(Mutex::new(ScriptedRouter::default()));
    let daemon = start_daemon(&mut sim, router);
    sim.client("gateway", async move {
        let (gateway, mut outputs) = GatewayHandle::new(
            Arc::new(TokioLinkClock::starting_now()),
            NegativeControls::none(),
        );
        dial(&gateway).await;
        hello(&mut outputs).await;
        gateway.send(GatewayCommand::OpenFollow {
            session: session("a"),
            after: EventNumber(0),
            focus: screen(),
        });
        let mut handed: Vec<u64> = Vec::new();
        let live = |range: std::ops::RangeInclusive<u64>| {
            for event in range {
                daemon.send(DaemonCommand::Live {
                    session: session("a"),
                    event: SourceEvent {
                        event: EventNumber(event),
                        frame: frame(event),
                    },
                });
            }
        };
        async fn collect(
            outputs: &mut mpsc::UnboundedReceiver<GatewayOutput>,
            handed: &mut Vec<u64>,
            through: u64,
        ) {
            while handed.last().copied().unwrap_or(0) < through {
                let event = next(outputs, Duration::from_secs(5), |output| match output {
                    GatewayOutput::LiveEvent { event, .. } => Some(event.0),
                    _ => None,
                })
                .await
                .expect("live event arrives");
                handed.push(event);
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        live(1..=10);
        collect(&mut outputs, &mut handed, 10).await;
        // The scripted plugin witnesses everything handed on.
        gateway.send(GatewayCommand::Witness(WitnessAnswer {
            through: EventNumber(10),
            history: 1,
            coverage: Coverage::Known,
            verdict: WitnessVerdict::Yes,
        }));
        // The Router cuts the follow off for falling behind: certified.
        daemon.send(DaemonCommand::EndFollow {
            session: session("a"),
            end: FollowEnd::Continue,
        });
        let resumed = next(
            &mut outputs,
            Duration::from_secs(5),
            |output| match output {
                GatewayOutput::Follow(FollowEffect::OpenAttempt(start)) => Some(*start),
                _ => None,
            },
        )
        .await;
        assert_eq!(
            resumed,
            Some(agentstudio_link_wire::FollowStart::After {
                position: EventNumber(10)
            }),
            "certified continuation resumes after the witnessed position"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        live(11..=15);
        collect(&mut outputs, &mut handed, 15).await;
        // Events 13..=15 are handed on but never witnessed; then a cut.
        gateway.send(GatewayCommand::Witness(WitnessAnswer {
            through: EventNumber(12),
            history: 1,
            coverage: Coverage::Known,
            verdict: WitnessVerdict::Yes,
        }));
        turmoil::partition("gateway", "daemon");
        gateway.send(GatewayCommand::AbandonConnection);
        tokio::time::sleep(Duration::from_secs(1)).await;
        turmoil::repair("gateway", "daemon");
        dial(&gateway).await;
        let rebase = next(&mut outputs, Duration::from_secs(5), |output| {
            matches!(output, GatewayOutput::Follow(FollowEffect::NeedBaseline)).then_some(())
        })
        .await;
        assert!(
            rebase.is_some(),
            "a reconnect takes a new witnessed baseline"
        );
        // The session moved on while the link was down: the newest cut is
        // 20, and 13..=20 are inside the baseline page, never replayed.
        gateway.send(GatewayCommand::BaselineWitnessed {
            history: 1,
            cut: EventNumber(20),
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        live(21..=25);
        collect(&mut outputs, &mut handed, 25).await;
        let expected: Vec<u64> = (1..=15).chain(21..=25).collect();
        assert_eq!(handed, expected, "each event once, in the source's order");
        Ok(())
    });
    sim.run().unwrap();
}

fn page_with_focus(id: u64, name: &str, focus: ScreenFocus) -> PageRequest {
    PageRequest {
        focus,
        ..page(id, name)
    }
}

async fn wait_for_read(router: &Arc<Mutex<ScriptedRouter>>, request: RequestId) {
    while !router.lock().unwrap().reads.contains(&request) {
        tokio::time::sleep(TURN).await;
    }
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
            Arc::new(TokioLinkClock::starting_now()),
            NegativeControls::none(),
        );
        dial(&gateway).await;
        hello(&mut outputs).await;
        gateway.send(GatewayCommand::PausePageReading(RequestId(1)));
        gateway.send(GatewayCommand::RequestPage(page(1, "a")));
        wait_for_read(&router, RequestId(1)).await;
        // The daemon fills the stream's credit and waits: the read is open.
        tokio::time::sleep(Duration::from_millis(200)).await;
        gateway.send(GatewayCommand::CancelPage(RequestId(1)));
        tokio::time::sleep(TURN * 2).await;
        turmoil::hold("gateway", "daemon");
        // The page's data is all here; the screen would read it now.
        gateway.send(GatewayCommand::ResumePageReading(RequestId(1)));
        tokio::time::sleep(Duration::from_secs(1)).await;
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
        assert!(
            at.saturating_duration_since(released) <= agentstudio_link_wire::limits::RELEASE_TIME,
            "released {:?} after the cancel arrived",
            at.saturating_duration_since(released)
        );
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
/// first from that moment.
#[test]
fn turmoil_link_a_switch_delayed_behind_the_new_sessions_request_still_puts_it_first() {
    let mut sim = simulation();
    let router = Arc::new(Mutex::new(ScriptedRouter {
        page_items: Some(100),
        item_bytes: Some(10_000),
        ..ScriptedRouter::default()
    }));
    let daemon = start_daemon(&mut sim, router.clone());
    sim.client("gateway", async move {
        let (gateway, mut outputs) = GatewayHandle::new(
            Arc::new(TokioLinkClock::starting_now()),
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
        gateway.send(GatewayCommand::Switch(switched));
        let order = daemon.stats().offered_order;
        assert!(!order.is_empty(), "history was offered after the switch");
        assert!(
            order[0].1,
            "the first history offered after the request is the new session's: {order:?}"
        );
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

/// One follow across a cut, with a scripted screen: it applied events 1..=10
/// of the 12 handed on, and was witnessed through 8. Returns what the screen
/// ends up holding.
fn follow_across_a_cut(controls: NegativeControls) -> Vec<u64> {
    let mut sim = simulation();
    let router = Arc::new(Mutex::new(ScriptedRouter::default()));
    let daemon = start_daemon(&mut sim, router.clone());
    let screen_record = Arc::new(Mutex::new(Vec::new()));
    let result = screen_record.clone();
    sim.client("gateway", async move {
        let (gateway, mut outputs) =
            GatewayHandle::new(Arc::new(TokioLinkClock::starting_now()), controls);
        dial(&gateway).await;
        hello(&mut outputs).await;
        gateway.send(GatewayCommand::OpenFollow {
            session: session("a"),
            after: EventNumber(0),
            focus: screen(),
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        let write = |events: std::ops::RangeInclusive<u64>, live: bool| {
            for event in events {
                router.lock().unwrap().log.push(event);
                if live {
                    daemon.send(DaemonCommand::Live {
                        session: session("a"),
                        event: SourceEvent {
                            event: EventNumber(event),
                            frame: frame(event),
                        },
                    });
                }
            }
        };
        let mut handed = 0;
        write(1..=12, true);
        while handed < 12 {
            let event = next(
                &mut outputs,
                Duration::from_secs(5),
                |output| match output {
                    GatewayOutput::LiveEvent { event, .. } => Some(event.0),
                    _ => None,
                },
            )
            .await
            .expect("live event");
            handed = event;
            // The screen applied 1..=10; 11 and 12 were still queued at the cut.
            if event <= 10 {
                screen_record.lock().unwrap().push(event);
            }
        }
        gateway.send(GatewayCommand::Witness(WitnessAnswer {
            through: EventNumber(8),
            history: 1,
            coverage: Coverage::Known,
            verdict: WitnessVerdict::Yes,
        }));
        tokio::time::sleep(Duration::from_millis(50)).await;
        turmoil::partition("gateway", "daemon");
        gateway.send(GatewayCommand::AbandonConnection);
        // The session moves on while the link is down.
        write(13..=14, false);
        tokio::time::sleep(Duration::from_secs(1)).await;
        turmoil::repair("gateway", "daemon");
        dial(&gateway).await;
        // Until the screen knows whether a rebase is asked, every live event
        // that arrives is applied as it comes (a wrong build sends some).
        let mut rebase = false;
        while let Some(output) =
            next(
                &mut outputs,
                Duration::from_millis(300),
                |output| match output {
                    GatewayOutput::Follow(FollowEffect::NeedBaseline) => Some(None),
                    GatewayOutput::LiveEvent { event, .. } => Some(Some(event.0)),
                    _ => None,
                },
            )
            .await
        {
            match output {
                None => {
                    rebase = true;
                    break;
                }
                Some(event) => screen_record.lock().unwrap().push(event),
            }
        }
        if rebase {
            // The new witnessed baseline replaces the screen at the newest cut.
            *screen_record.lock().unwrap() = (1..=14).collect();
            gateway.send(GatewayCommand::BaselineWitnessed {
                history: 1,
                cut: EventNumber(14),
            });
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        write(15..=17, true);
        loop {
            let event = next(
                &mut outputs,
                Duration::from_secs(2),
                |output| match output {
                    GatewayOutput::LiveEvent { event, .. } => Some(event.0),
                    _ => None,
                },
            )
            .await;
            let Some(event) = event else {
                break;
            };
            screen_record.lock().unwrap().push(event);
            if event == 17 {
                break;
            }
        }
        Ok(())
    });
    sim.run().unwrap();
    result.lock().unwrap().clone()
}

#[test]
fn turmoil_link_both_wrong_resumes_fail_and_the_witnessed_baseline_holds() {
    let expected: Vec<u64> = (1..=17).collect();
    assert_eq!(
        follow_across_a_cut(NegativeControls::none()),
        expected,
        "the new witnessed baseline: each event once, in order"
    );
    if !cfg!(feature = "test-support") {
        println!("the forced wrong resumes need --features test-support; product arm only");
        return;
    }
    let from_daemon = follow_across_a_cut(NegativeControls {
        resume_from_daemon_position: true,
        ..NegativeControls::none()
    });
    assert_ne!(from_daemon, expected, "resume from the daemon's position");
    assert!(
        !from_daemon.contains(&11) && !from_daemon.contains(&12),
        "it misses what was handed on but never applied: {from_daemon:?}"
    );
    let from_old_witness = follow_across_a_cut(NegativeControls {
        resume_from_pre_loss_witness: true,
        ..NegativeControls::none()
    });
    assert_ne!(
        from_old_witness, expected,
        "resume from the pre-loss witness"
    );
    let repeats = from_old_witness
        .iter()
        .filter(|event| **event == 9 || **event == 10)
        .count();
    assert_eq!(
        repeats, 4,
        "it repeats what was applied but not yet witnessed: {from_old_witness:?}"
    );
}
