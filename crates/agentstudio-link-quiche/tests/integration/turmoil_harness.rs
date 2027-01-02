#![expect(clippy::disallowed_methods, reason = "T-0368")]
//! The V6 harness: the real `GatewayLink` and `DaemonLink` run against
//! each other on a Turmoil simulated network. Only the transport
//! (`MuxTransport`), the Router (a scripted source) and the plugin's witness
//! answers are stand-ins (D17). What the gateway hands on is compared with an
//! independent oracle: the scripted source's own ordered record. Not native
//! QUIC, the Router, admission or the plugin.
//!
//! Every simulation is seeded from `LINK_TURMOIL_SEED` (default
//! `DEFAULT_TURMOIL_SEED`) and prints the seed it used, so a failure replays
//! exactly with that seed.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agentstudio_link_core::FollowEffect;
use agentstudio_link_quiche::{
    DaemonCommand, DaemonHandle, GatewayHandle, GatewayOutput, GatewayOutputs, LinkSide,
    NegativeControls, ScriptedSource, SourceEvent, SourcePage,
};
use agentstudio_link_wire::{
    ConnectionNumber, EventNumber, PageEnd, PageQuery, PageRange, PageRequest, RequestId,
    RouterFrame, ScreenFocus, SessionRef, SwitchNumber,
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

/// The seed every simulation uses unless `LINK_TURMOIL_SEED` names another.
pub(crate) const DEFAULT_TURMOIL_SEED: u64 = 0x4D33_5636;

/// The seed this run uses: `LINK_TURMOIL_SEED` when set (decimal), else the
/// default. A value that does not parse fails the test rather than silently
/// running another seed.
pub(crate) fn turmoil_seed() -> u64 {
    match std::env::var("LINK_TURMOIL_SEED") {
        Ok(value) => value
            .parse()
            .unwrap_or_else(|_| panic!("LINK_TURMOIL_SEED={value:?} is not a u64")),
        Err(_) => DEFAULT_TURMOIL_SEED,
    }
}

/// A simulation seeded with `turmoil_seed()`, which it prints first so a
/// failing run replays exactly: `LINK_TURMOIL_SEED=<seed> cargo gc nextest run ...`.
pub(crate) fn simulation() -> turmoil::Sim<'static> {
    let seed = turmoil_seed();
    println!("turmoil rng_seed={seed} (replay with LINK_TURMOIL_SEED={seed})");
    turmoil::Builder::new()
        .simulation_duration(Duration::from_secs(180))
        .tick_duration(Duration::from_millis(1))
        .rng_seed(seed)
        .build()
}

pub(crate) fn start_daemon(
    sim: &mut turmoil::Sim<'static>,
    router: Arc<Mutex<ScriptedRouter>>,
) -> DaemonHandle {
    start_daemon_with(sim, router)
}

/// As `start_daemon`, for any source behind the daemon.
pub(crate) fn start_daemon_with(
    sim: &mut turmoil::Sim<'static>,
    source: Arc<Mutex<dyn ScriptedSource>>,
) -> DaemonHandle {
    let daemon = DaemonHandle::new(source, NegativeControls::none());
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

pub(crate) fn page_with_focus(id: u64, name: &str, focus: ScreenFocus) -> PageRequest {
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
