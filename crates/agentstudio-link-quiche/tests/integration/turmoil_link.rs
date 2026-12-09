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

use agentstudio_link_core::{
    Coverage, FollowEffect, FollowTerminal, WitnessAnswer, WitnessVerdict,
};
use agentstudio_link_quiche::{
    DaemonCommand, DaemonHandle, GatewayCommand, GatewayHandle, GatewayOutput, GatewayOutputs,
    LinkSide, NegativeControls, ScriptedSource, SourceEvent, SourcePage, TokioLinkClock,
};
use agentstudio_link_wire::wire_limits::PAGE_DEADLINE;
use agentstudio_link_wire::{
    ConnectionNumber, ControlRefusal, EventNumber, FollowEnd, PageEnd, PageFailureReason,
    PageQuery, PageRange, PageRefusalReason, PageRequest, RequestId, RouterFrame, ScreenFocus,
    SessionRef, SwitchNumber, WireVersion,
};
use tokio::sync::{mpsc, watch};
use turmoil::net::{TcpListener, TcpStream};

use crate::mux_transport::{MuxFrame, MuxTransport, read_frame, write_frames};

const PORT: u16 = 7400;
pub(crate) const TURN: Duration = Duration::from_millis(5);

pub(crate) fn session(name: &str) -> SessionRef {
    SessionRef {
        session_id: name.to_owned(),
        history: 1,
    }
}

pub(crate) fn screen() -> ScreenFocus {
    ScreenFocus {
        switch_number: SwitchNumber(1),
        session: session("a"),
    }
}

pub(crate) fn frame(seed: u64) -> RouterFrame {
    RouterFrame::new(vec![(seed % 251) as u8; 48]).unwrap()
}

pub(crate) fn page(id: u64, name: &str) -> PageRequest {
    PageRequest {
        request_id: RequestId(id),
        session: session(name),
        query: PageQuery::History {
            range: PageRange::Newest { max_items: 20 },
        },
        focus: screen(),
    }
}

pub(crate) fn page_frame(request: u64, index: u64, len: Option<usize>) -> RouterFrame {
    RouterFrame::new(vec![
        ((request * 10 + index) % 251) as u8;
        len.unwrap_or(48)
    ])
    .unwrap()
}

/// The scripted Router; its record is the oracle's source of truth.
#[derive(Default)]
pub(crate) struct ScriptedRouter {
    pub(crate) reads: Vec<RequestId>,
    pub(crate) cancelled: Vec<(RequestId, tokio::time::Instant)>,
    pub(crate) endings: BTreeMap<String, PageEnd>,
    pub(crate) page_items: Option<u64>,
    pub(crate) item_bytes: Option<usize>,
    /// Items per page for one session, ahead of `page_items`.
    pub(crate) page_items_for: BTreeMap<String, u64>,
    /// Every live event the session wrote, in order.
    pub(crate) log: Vec<u64>,
    /// Sessions whose reads the Router takes and then never answers, with
    /// how many more reads stay silent.
    pub(crate) silent_reads: BTreeMap<String, u32>,
    /// A follow opened after this position gets nothing: the Router took
    /// the re-read and has not answered it yet.
    pub(crate) silent_follow_after: Option<u64>,
    /// The position each follow was opened after, in order.
    pub(crate) follows_after: Vec<u64>,
    /// The session every read named, in order.
    pub(crate) read_sessions: Vec<(RequestId, String)>,
}

impl ScriptedSource for ScriptedRouter {
    fn read_page(&mut self, request: &PageRequest) -> SourcePage {
        self.reads.push(request.request_id);
        self.read_sessions
            .push((request.request_id, request.session.session_id.clone()));
        if let Some(remaining) = self.silent_reads.get_mut(&request.session.session_id)
            && *remaining > 0
        {
            *remaining -= 1;
            // Taken, and nothing written for it: the daemon goes silent on
            // this request while the connection stays up.
            let mut silent = SourcePage::ending(PageEnd::Cancelled);
            silent.raw_bytes_follow = true;
            return silent;
        }
        match self.endings.get(&request.session.session_id) {
            Some(end) => SourcePage::ending(end.clone()),
            None => {
                let count = self
                    .page_items_for
                    .get(&request.session.session_id)
                    .copied()
                    .or(self.page_items)
                    .unwrap_or(3);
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
        self.follows_after.push(after.0);
        if self.silent_follow_after == Some(after.0) {
            return Vec::new();
        }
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

pub(crate) fn simulation() -> turmoil::Sim<'static> {
    turmoil::Builder::new()
        .simulation_duration(Duration::from_secs(180))
        .tick_duration(Duration::from_millis(1))
        .build()
}

pub(crate) fn start_daemon(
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

pub(crate) async fn dial(gateway: &GatewayHandle) -> ConnectionNumber {
    let number = gateway.dial().unwrap();
    let socket = TcpStream::connect(("daemon", PORT)).await.unwrap();
    let (side, wake) = gateway.side_for(number);
    tokio::spawn(drive(side, socket, false, wake));
    number
}

pub(crate) async fn next<T>(
    outputs: &mut GatewayOutputs,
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

/// Live events handed on until `through` arrives (or one is late), in the
/// order they came.
pub(crate) async fn collect_live(
    outputs: &mut GatewayOutputs,
    handed: &mut Vec<u64>,
    through: u64,
) {
    while handed.last().copied().unwrap_or(0) < through {
        let event = next(outputs, Duration::from_secs(5), |output| match output {
            GatewayOutput::LiveEvent { event, .. } => Some(event.0),
            _ => None,
        })
        .await
        .unwrap_or_else(|| panic!("live events up to {through} arrive: {handed:?}"));
        handed.push(event);
    }
}

/// The session writes `events` to its log; with `live`, the daemon also
/// sends each on the follow as it is written.
pub(crate) fn write_events(
    router: &Arc<Mutex<ScriptedRouter>>,
    daemon: &DaemonHandle,
    events: std::ops::RangeInclusive<u64>,
    live: bool,
) {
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
}

pub(crate) async fn follow_effect(outputs: &mut GatewayOutputs) -> Option<FollowEffect> {
    next(outputs, Duration::from_secs(5), |output| match output {
        GatewayOutput::Follow(effect) => Some(*effect),
        _ => None,
    })
    .await
}

pub(crate) async fn wait_for_follow_after(
    router: &Arc<Mutex<ScriptedRouter>>,
    after: u64,
    opened: usize,
) {
    while router
        .lock()
        .unwrap()
        .follows_after
        .iter()
        .filter(|position| **position == after)
        .count()
        < opened
    {
        tokio::time::sleep(TURN).await;
    }
}

pub(crate) async fn hello(outputs: &mut GatewayOutputs) {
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
        async fn collect(outputs: &mut GatewayOutputs, handed: &mut Vec<u64>, through: u64) {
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

pub(crate) async fn wait_for_read(router: &Arc<Mutex<ScriptedRouter>>, request: RequestId) {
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

/// The Router cuts the follow off with every report witnessed: certified
/// continuation reads again from the witnessed position. It then finds that
/// position can no longer be read and ends the follow as start again: the
/// follow ends, nothing more is handed on, and it is not opened again.
#[test]
fn turmoil_link_a_position_that_can_no_longer_be_read_ends_the_follow_as_start_again() {
    let mut sim = simulation();
    let router = Arc::new(Mutex::new(ScriptedRouter::default()));
    let daemon = start_daemon(&mut sim, router.clone());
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
        tokio::time::sleep(Duration::from_millis(200)).await;
        write_events(&router, &daemon, 1..=5, true);
        let mut handed = Vec::new();
        collect_live(&mut outputs, &mut handed, 5).await;
        gateway.send(GatewayCommand::Witness(WitnessAnswer {
            through: EventNumber(5),
            history: 1,
            coverage: Coverage::Known,
            verdict: WitnessVerdict::Yes,
        }));
        daemon.send(DaemonCommand::EndFollow {
            session: session("a"),
            end: FollowEnd::Continue,
        });
        let ending = next(
            &mut outputs,
            Duration::from_secs(5),
            |output| match output {
                GatewayOutput::FollowEnded(end) => Some(*end),
                _ => None,
            },
        )
        .await;
        assert_eq!(ending, Some(FollowEnd::Continue));
        assert_eq!(
            follow_effect(&mut outputs).await,
            Some(FollowEffect::OpenAttempt(
                agentstudio_link_wire::FollowStart::After {
                    position: EventNumber(5)
                }
            )),
            "certified continuation reads again from the witnessed position"
        );
        wait_for_follow_after(&router, 5, 1).await;
        // The Router can no longer read from 5: it ends the follow.
        daemon.send(DaemonCommand::EndFollow {
            session: session("a"),
            end: FollowEnd::StartAgain,
        });
        let ending = next(
            &mut outputs,
            Duration::from_secs(5),
            |output| match output {
                GatewayOutput::FollowEnded(end) => Some(*end),
                _ => None,
            },
        )
        .await;
        assert_eq!(ending, Some(FollowEnd::StartAgain));
        assert_eq!(
            follow_effect(&mut outputs).await,
            Some(FollowEffect::Ended(FollowTerminal::Ended(
                FollowEnd::StartAgain
            ))),
            "the follow ends as start again"
        );
        write_events(&router, &daemon, 6..=8, true);
        let more = next(
            &mut outputs,
            Duration::from_secs(2),
            |output| match output {
                GatewayOutput::LiveEvent { event, .. } => Some(format!("live {}", event.0)),
                GatewayOutput::Follow(effect) => Some(format!("{effect:?}")),
                _ => None,
            },
        )
        .await;
        assert_eq!(more, None, "nothing more is handed on or opened");
        assert_eq!(handed, vec![1, 2, 3, 4, 5]);
        assert_eq!(
            router.lock().unwrap().follows_after,
            vec![0, 5],
            "no attempt after the follow ended"
        );
        Ok(())
    });
    sim.run().unwrap();
}

/// A live piece that does not continue from the text held: the stretch
/// after the last event handed on is asked for again. The connection is
/// lost while that stretch is being read again; after the reconnect a new
/// witnessed baseline is taken and the follow resumes after its cut, with
/// nothing repeated and nothing from inside the baseline handed on.
#[test]
fn turmoil_link_a_live_piece_out_of_step_rereads_and_a_loss_during_the_reread_rebases() {
    let mut sim = simulation();
    let router = Arc::new(Mutex::new(ScriptedRouter {
        silent_follow_after: Some(5),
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
        gateway.send(GatewayCommand::OpenFollow {
            session: session("a"),
            after: EventNumber(0),
            focus: screen(),
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        write_events(&router, &daemon, 1..=5, true);
        let mut handed = Vec::new();
        collect_live(&mut outputs, &mut handed, 5).await;
        // Piece 6 is lost before the link; 7 does not continue from 5.
        write_events(&router, &daemon, 6..=6, false);
        daemon.send(DaemonCommand::SkipLiveFrame {
            session: session("a"),
        });
        write_events(&router, &daemon, 7..=7, true);
        assert_eq!(
            follow_effect(&mut outputs).await,
            Some(FollowEffect::RereadStretch {
                after: EventNumber(5)
            }),
            "the text after the last event handed on is asked for again"
        );
        // The Router has taken the re-read and not answered it: the stretch
        // is being read again when the connection is lost.
        wait_for_follow_after(&router, 5, 1).await;
        turmoil::partition("gateway", "daemon");
        gateway.send(GatewayCommand::AbandonConnection);
        assert!(
            next(&mut outputs, Duration::from_secs(5), |output| {
                matches!(output, GatewayOutput::ConnectionLost { .. }).then_some(())
            })
            .await
            .is_some()
        );
        write_events(&router, &daemon, 8..=9, false);
        tokio::time::sleep(Duration::from_secs(1)).await;
        turmoil::repair("gateway", "daemon");
        dial(&gateway).await;
        assert_eq!(
            follow_effect(&mut outputs).await,
            Some(FollowEffect::NeedBaseline),
            "after the loss, a new witnessed baseline"
        );
        gateway.send(GatewayCommand::BaselineWitnessed {
            history: 1,
            cut: EventNumber(9),
        });
        assert_eq!(
            follow_effect(&mut outputs).await,
            Some(FollowEffect::OpenAttempt(
                agentstudio_link_wire::FollowStart::After {
                    position: EventNumber(9)
                }
            )),
            "the follow resumes after the baseline's cut"
        );
        wait_for_follow_after(&router, 9, 1).await;
        write_events(&router, &daemon, 10..=12, true);
        collect_live(&mut outputs, &mut handed, 12).await;
        assert_eq!(
            handed,
            vec![1, 2, 3, 4, 5, 10, 11, 12],
            "6 to 9 are inside the baseline; nothing repeats"
        );
        Ok(())
    });
    sim.run().unwrap();
}

/// After a reconnect, the old connection's last live events arrive late on
/// the new one: each is dropped and counted, and what is handed on is
/// exactly the source's events, each once and in order.
#[test]
fn turmoil_link_old_connection_live_data_on_the_new_connection_is_dropped_and_counted() {
    let mut sim = simulation();
    let router = Arc::new(Mutex::new(ScriptedRouter::default()));
    let daemon = start_daemon(&mut sim, router.clone());
    sim.client("gateway", async move {
        let (gateway, mut outputs) = GatewayHandle::new(
            Arc::new(TokioLinkClock::starting_now()),
            NegativeControls::none(),
        );
        let first = dial(&gateway).await;
        hello(&mut outputs).await;
        gateway.send(GatewayCommand::OpenFollow {
            session: session("a"),
            after: EventNumber(0),
            focus: screen(),
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        write_events(&router, &daemon, 1..=5, true);
        let mut handed = Vec::new();
        collect_live(&mut outputs, &mut handed, 5).await;
        turmoil::partition("gateway", "daemon");
        gateway.send(GatewayCommand::AbandonConnection);
        tokio::time::sleep(Duration::from_secs(1)).await;
        turmoil::repair("gateway", "daemon");
        let second = dial(&gateway).await;
        assert_ne!(first, second);
        assert_eq!(
            follow_effect(&mut outputs).await,
            Some(FollowEffect::NeedBaseline)
        );
        gateway.send(GatewayCommand::BaselineWitnessed {
            history: 1,
            cut: EventNumber(5),
        });
        wait_for_follow_after(&router, 5, 1).await;
        let stale_before = gateway.stats().stale_frames_dropped;
        // The old connection's last three events, delivered late on the new
        // connection's follow stream, still naming the old connection.
        for event in 3..=5 {
            daemon.send(DaemonCommand::LateLiveFromConnection {
                session: session("a"),
                connection: first,
                event: SourceEvent {
                    event: EventNumber(event),
                    frame: frame(event),
                },
            });
        }
        write_events(&router, &daemon, 6..=8, true);
        collect_live(&mut outputs, &mut handed, 8).await;
        assert_eq!(
            handed,
            (1..=8).collect::<Vec<u64>>(),
            "exactly the source's events, each once, in order"
        );
        let dropped = gateway.stats().stale_frames_dropped - stale_before;
        assert_eq!(
            dropped, 3,
            "each late old-connection event is dropped and counted"
        );
        Ok(())
    });
    sim.run().unwrap();
}
