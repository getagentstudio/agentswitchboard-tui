//! One live-link run: Central, the fake Router, the real daemon
//! (`DaemonBridgeServer`, its ML-DSA-65 identity on stock tokio-quiche over
//! loopback UDP) and the real gateway end, dialling through Central's
//! introduction with a real workspace ticket.
//!
//! The gateway's outputs are teed: one copy goes to the gateway's
//! `LinkSessionSource` when a case makes one, the other to the case's tap, so
//! a case can read what crossed the link as well as what the screen got.
//!
//! Time: the link, the tickets and the Router's ticket checks read one
//! injected `LinkClock` (a `ManualLinkClock` that only moves when the case
//! moves it, or for timing, a `TokioLinkClock`). A second `TokioLinkClock`,
//! the guard, only bounds a wait so a hang fails; nothing waits on it to
//! pass (link-quiche's V15 scene does the same).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use agentstudio_daemon::daemon_bridge_server::{DaemonBridgeConfig, DaemonBridgeServer};
use agentstudio_daemon::session_workspace_directory::FixedSessionWorkspaces;
use agentstudio_gateway::remote::link_session_addresses::FixedLinkSessions;
use agentstudio_gateway::remote::link_session_source::LinkSessionSource;
use agentstudio_gateway::session::session_source::{
    ObservationStream, SourcePageRequest, SourcePageSelector,
};
use agentstudio_gateway_contract::observation_records::{SessionObservation, TranscriptEvent};
use agentstudio_gateway_contract::session_contract::{EndpointRef, ObserveArguments, SessionRef};
use agentstudio_link_core::{
    AuthorityFenceState, Coverage, DirectoryFeedEvent, WitnessAnswer, WitnessVerdict,
};
use agentstudio_link_quiche::{
    DaemonAuthority, GatewayCommand, GatewayHandle, GatewayOutput, LinkClock, ManualLinkClock,
    MlDsa65DaemonIdentity, NegativeControls, PeerDirectory, TokioLinkClock, UNREAD_UNIX_ORIGIN_MS,
    WindowProfile, connect_gateway_introduced,
};
use agentstudio_link_wire::{
    CheckedPage, EventNumber, PageEnd, PageQuery, PageRequest, RequestId, RouterCallArguments,
    RouterReadTool, ScreenFocus, SessionRef as LinkSessionRef, SwitchNumber, WorkspaceTicketBytes,
};
use futures_util::StreamExt;
use switchboard_session_payloads::Item;
use tokio::sync::{Notify, mpsc};

use crate::central_ticket_fixture::{Central, UTC_START_MS, workspace};
use crate::fake_router_sessions::{FakeSession, SessionKeeping, sized_item};
use crate::fake_session_router::{FakeSessionRouter, RouterFaults};

/// The longest one expected outcome may take on loopback.
pub const OUTCOME_LIMIT: Duration = Duration::from_secs(20);
/// The most bytes a screen read asks for: more than the daemon lets a page take.
pub const SCREEN_PAGE_BYTES: u32 = 512 * 1024;
/// One item at the link's size bar (R16).
pub const BAR_ITEM_BYTES: usize = 384 * 1024;
/// One item past the link's 512 KiB frame limit.
pub const OVERSIZED_ITEM_BYTES: usize = 600 * 1024;

/// A 40-message session in workspace 0, saved.
pub const FORTY: &str = "s-forty";
/// A short session in workspace 0 nobody watches.
pub const QUIET: &str = "s-quiet";
/// A session in workspace 1, which the ticket does not grant.
pub const ELSEWHERE: &str = "s-elsewhere";
/// A session local to this Mac: in no workspace.
pub const LOCAL_ONLY: &str = "s-local";
/// A session in workspace 0 kept by one in-memory Router run.
pub const IN_MEMORY: &str = "s-run";
/// A session in workspace 0 whose newest item is 384 KiB.
pub const AT_THE_BAR: &str = "s-large";
/// A session in workspace 0 whose newest item is 600 KiB.
pub const PAST_THE_BAR: &str = "s-oversized";

/// The far Mac's sessions, as the fake Router keeps them.
pub fn sessions() -> Vec<FakeSession> {
    let saved = SessionKeeping::Saved;
    let mut at_the_bar = FakeSession::new(AT_THE_BAR, 6, Some(workspace(0)), saved, 2);
    at_the_bar.items.push(sized_item(3, BAR_ITEM_BYTES));
    let mut past_the_bar = FakeSession::new(PAST_THE_BAR, 7, Some(workspace(0)), saved, 1);
    past_the_bar.items.push(sized_item(2, OVERSIZED_ITEM_BYTES));
    vec![
        FakeSession::new(FORTY, 1, Some(workspace(0)), saved, 40),
        FakeSession::new(QUIET, 2, Some(workspace(0)), saved, 3),
        FakeSession::new(ELSEWHERE, 3, Some(workspace(1)), saved, 10),
        FakeSession::new(LOCAL_ONLY, 4, None, saved, 3),
        FakeSession::new(
            IN_MEMORY,
            5,
            Some(workspace(0)),
            SessionKeeping::InMemory,
            5,
        ),
        at_the_bar,
        past_the_bar,
    ]
}

/// Which clock the run's link reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SceneClock {
    /// Moves only when the case moves it.
    Manual,
    /// Tokio's clock, for paired timing.
    Tokio,
}

/// The gateway's name for session `name`.
pub fn target(name: &str) -> SessionRef {
    SessionRef {
        endpoint: EndpointRef {
            // Synthetic fixture ids, not any real Router's. An endpoint id starts with a
            // lowercase letter, as the gateway's contract requires of every target.
            service_id: "01900000-0000-7000-8000-000000000050".to_owned(),
            endpoint_id: "far-mac-0051".to_owned(),
        },
        session_id: name.to_owned(),
    }
}

/// The link's name for session `name`: attachment generation 1.
pub fn link_session(name: &str) -> LinkSessionRef {
    LinkSessionRef {
        session_id: name.to_owned(),
        history: 1,
    }
}

/// A screen read of `name`.
pub fn page_read(name: &str, selector: SourcePageSelector, limit: u32) -> SourcePageRequest {
    SourcePageRequest {
        target: target(name),
        selector,
        item_limit: limit,
        max_bytes: SCREEN_PAGE_BYTES,
    }
}

/// The screen watching `name`: its newest 20 items, then live.
pub fn watch(name: &str) -> ObserveArguments {
    ObserveArguments {
        target: target(name),
        timeout_seconds: 60,
        max_events: 20,
        max_bytes: usize::try_from(SCREEN_PAGE_BYTES).unwrap(),
        after_sequence: None,
        epoch: None,
    }
}

/// An item's place, read from its bytes.
pub fn order_of(item_json: &str) -> u64 {
    serde_json::from_str::<Item>(item_json).unwrap().order.get()
}

/// How a raw link ask ended.
#[derive(Debug)]
pub enum RawAnswer {
    Page(CheckedPage),
    Ended(PageEnd),
}

impl RawAnswer {
    /// The Router's reply the link carried with an answered page.
    pub fn reply(&self) -> String {
        match self {
            Self::Page(CheckedPage {
                end: PageEnd::Answered { reply, .. },
                ..
            }) => String::from_utf8(reply.as_bytes().to_vec()).unwrap(),
            other => panic!("not an answered page: {other:?}"),
        }
    }
}

/// How far the teed outputs have gone: numbered as the fan-out hands each on
/// (1, 2, 3, ...), and the number of the last one the run's
/// `LinkSessionSource` finished routing. The tap and the source see the same
/// outputs in the same order, but the source routes them in its own task, so
/// an output seen on the tap may not have reached the source yet.
#[derive(Default)]
struct SourceProgress {
    forwarded: AtomicU64,
    routed: AtomicU64,
    routed_moved: Notify,
}

/// One run.
pub struct LiveLinkScene {
    pub central: Central,
    pub clock: Arc<dyn LinkClock>,
    manual: Option<ManualLinkClock>,
    pub guard: TokioLinkClock,
    pub router: FakeSessionRouter,
    pub daemon: DaemonBridgeServer,
    pub authority: DaemonAuthority,
    pub gateway: GatewayHandle,
    pub directory: PeerDirectory,
    pub tap: mpsc::UnboundedReceiver<GatewayOutput>,
    source_outputs: Option<mpsc::UnboundedReceiver<(u64, GatewayOutput)>>,
    source_progress: Arc<SourceProgress>,
}

impl LiveLinkScene {
    pub async fn start(faults: RouterFaults, scene_clock: SceneClock) -> Self {
        let central = Central::new();
        let guard = TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS);
        let (clock, manual): (Arc<dyn LinkClock>, _) = match scene_clock {
            SceneClock::Manual => {
                let manual = ManualLinkClock::at_unix_ms(UTC_START_MS);
                (Arc::new(manual.clone()), Some(manual))
            }
            SceneClock::Tokio => (Arc::new(TokioLinkClock::starting_now(UTC_START_MS)), None),
        };
        let sessions = sessions();
        let table: BTreeMap<String, _> = sessions
            .iter()
            .filter_map(|session| Some((session.session_id.clone(), session.workspace?)))
            .collect();
        let router = FakeSessionRouter::start(
            sessions,
            central.router_checks(clock.clone()),
            &central.machine_text(),
            faults,
            guard,
        )
        .await;
        let identity = MlDsa65DaemonIdentity::generate_ephemeral().unwrap();
        let authority = DaemonAuthority::new(
            clock.clone(),
            central.machine,
            central.organization,
            central.key_set(),
            central.fence(1),
        );
        let daemon = DaemonBridgeServer::start(
            DaemonBridgeConfig {
                bind: "127.0.0.1:0".parse().unwrap(),
                router: router.address,
                machine_id: central.machine_text(),
                authority: authority.clone(),
                serving_generation: 1,
                directory: Arc::new(FixedSessionWorkspaces::new(table)),
                clock: clock.clone(),
                profile: WindowProfile::Narrow,
                controls: NegativeControls::none(),
            },
            &identity,
        )
        .await
        .unwrap();
        let (gateway, mut outputs) = GatewayHandle::new(clock.clone(), NegativeControls::none());
        let directory = PeerDirectory::new();
        directory
            .apply(DirectoryFeedEvent::Snapshot {
                cursor: 1,
                records: vec![central.record(identity.raw_public_key(), 1, daemon.address)],
            })
            .unwrap();
        let (tap_sender, tap) = mpsc::unbounded_channel();
        let (source_sender, source_outputs) = mpsc::unbounded_channel();
        let source_progress = Arc::new(SourceProgress::default());
        let forwarding = source_progress.clone();
        tokio::spawn(async move {
            let mut number = 0;
            while let Some(output) = outputs.recv().await {
                number += 1;
                // Counted before the tap sees it, so a case that matched this
                // output on the tap reads a count at least this far.
                forwarding.forwarded.store(number, Ordering::Release);
                let _ = tap_sender.send(output.clone());
                let _ = source_sender.send((number, output));
            }
        });
        Self {
            central,
            clock,
            manual,
            guard,
            router,
            daemon,
            authority,
            gateway,
            directory,
            tap,
            source_outputs: Some(source_outputs),
            source_progress,
        }
    }

    pub async fn start_default() -> Self {
        Self::start(RouterFaults::default(), SceneClock::Manual).await
    }

    /// Moves the run's manual clock on by `by`; a Tokio-clock run has none.
    pub fn advance(&self, by: Duration) {
        self.manual
            .as_ref()
            .expect("a manual-clock run")
            .advance(by);
    }

    /// A ticket for workspace 0, issued now (each one its own id).
    pub fn ticket(&self) -> WorkspaceTicketBytes {
        if let Some(manual) = &self.manual {
            manual.advance(Duration::from_millis(1));
        }
        self.central
            .ticket(&[workspace(0)], self.clock.now_unix_ms())
    }

    /// Dials through Central's introduction and has the ticket accepted.
    pub async fn connect(&mut self) {
        connect_gateway_introduced(
            &self.gateway,
            &self.directory,
            self.central.machine,
            self.ticket(),
            WindowProfile::Narrow,
        )
        .await
        .unwrap();
        self.expect("the daemon accepted the ticket", |output| {
            matches!(output, GatewayOutput::WorkspaceTicketAccepted { .. }).then_some(())
        })
        .await;
        let accepted = self.source_progress.forwarded.load(Ordering::Acquire);
        self.wait_source_processed(accepted).await;
    }

    /// The gateway gives up its connection, as on a silent link.
    pub async fn cut_link(&mut self) {
        self.gateway.send(GatewayCommand::AbandonConnection);
        self.expect("the connection was lost", |output| {
            matches!(output, GatewayOutput::ConnectionLost { .. }).then_some(())
        })
        .await;
        let lost = self.source_progress.forwarded.load(Ordering::Acquire);
        self.wait_source_processed(lost).await;
    }

    /// Waits until the run's source has finished routing output `seq` (so a
    /// read right after a reconnect sees the newer connection); returns at
    /// once while no source was made. A hang past the guard fails.
    pub async fn wait_source_processed(&self, seq: u64) {
        if self.source_outputs.is_some() {
            return;
        }
        let progress = &self.source_progress;
        let mut guard = self
            .guard
            .sleep_until(self.guard.now().after(OUTCOME_LIMIT));
        loop {
            // Registered before the check, so a move between the two still wakes it.
            let moved = progress.routed_moved.notified();
            tokio::pin!(moved);
            moved.as_mut().enable();
            if progress.routed.load(Ordering::Acquire) >= seq {
                return;
            }
            tokio::select! {
                () = &mut moved => {}
                () = &mut guard => panic!("the source never routed output {seq}"),
            }
        }
    }

    /// The gateway's session source over this run's link. Once per run.
    pub fn source(&mut self) -> Arc<LinkSessionSource> {
        Arc::new(self.link_source())
    }

    /// As `source`, owned, for a gateway server that holds it. Once per run.
    pub fn link_source(&mut self) -> LinkSessionSource {
        let outputs = self.source_outputs.take().expect("one source per run");
        let progress = self.source_progress.clone();
        // The source routes each output before it asks for the next one, so
        // the ask for the next one marks the last one routed.
        let outputs = futures_util::stream::unfold(
            (outputs, None, progress),
            |(mut outputs, handed, progress): (_, Option<u64>, Arc<SourceProgress>)| async move {
                if let Some(seq) = handed {
                    progress.routed.store(seq, Ordering::Release);
                    progress.routed_moved.notify_waiters();
                }
                let (seq, output) = outputs.recv().await?;
                Some((output, (outputs, Some(seq), progress)))
            },
        );
        let addresses = FixedLinkSessions::new(
            [
                FORTY,
                QUIET,
                ELSEWHERE,
                LOCAL_ONLY,
                IN_MEMORY,
                AT_THE_BAR,
                PAST_THE_BAR,
                "s-missing",
            ]
            .map(|name| (target(name), link_session(name))),
        );
        let gateway = self.gateway.clone();
        LinkSessionSource::new(
            Arc::new(move |command| gateway.send(command)),
            outputs,
            Arc::new(addresses),
        )
    }

    /// The first tap output `pick` accepts; `pick` sees every output before it.
    pub async fn expect<T>(
        &mut self,
        what: &str,
        mut pick: impl FnMut(&GatewayOutput) -> Option<T>,
    ) -> T {
        let mut guard = self
            .guard
            .sleep_until(self.guard.now().after(OUTCOME_LIMIT));
        loop {
            let output = tokio::select! {
                output = self.tap.recv() => output.expect("the gateway's outputs stay open"),
                () = &mut guard => panic!("no output: {what}"),
            };
            if let Some(found) = pick(&output) {
                return found;
            }
        }
    }

    /// One Router call asked straight on the link, and how it ended.
    pub async fn raw_call(
        &mut self,
        request: u64,
        name: &str,
        tool: RouterReadTool,
        arguments: &str,
    ) -> RawAnswer {
        self.ask_raw(request, name, tool, arguments);
        self.raw_answer(request).await
    }

    /// Asks one Router call straight on the link, without waiting for it.
    pub fn ask_raw(&self, request: u64, name: &str, tool: RouterReadTool, arguments: &str) {
        let session = link_session(name);
        self.gateway.send(GatewayCommand::RequestPage(PageRequest {
            request_id: RequestId(request),
            session: session.clone(),
            query: PageQuery::RouterCall {
                tool,
                arguments: RouterCallArguments::new(arguments.as_bytes().to_vec()).unwrap(),
            },
            focus: ScreenFocus {
                switch_number: SwitchNumber(1),
                session,
            },
        }));
    }

    /// How the raw call `request` ended on the link.
    pub async fn raw_answer(&mut self, request: u64) -> RawAnswer {
        self.expect("the raw call's answer", |output| match output {
            GatewayOutput::PagePublished {
                request: id, page, ..
            } if *id == RequestId(request) => Some(RawAnswer::Page(page.clone())),
            GatewayOutput::PageEnded { request: id, end } if *id == RequestId(request) => {
                Some(RawAnswer::Ended(end.clone()))
            }
            _ => None,
        })
        .await
    }

    /// Opens the link's follow of `name` after `after`, as the screen would.
    pub fn open_follow(&self, name: &str, after: u64) {
        let session = link_session(name);
        self.gateway.send(GatewayCommand::OpenFollow {
            session: session.clone(),
            after: EventNumber(after),
            focus: ScreenFocus {
                switch_number: SwitchNumber(2),
                session,
            },
        });
    }

    /// The screen says it holds everything through `through`.
    pub fn witness(&self, through: u64) {
        self.gateway.send(GatewayCommand::Witness(WitnessAnswer {
            through: EventNumber(through),
            history: 1,
            coverage: Coverage::Known,
            verdict: WitnessVerdict::Yes,
        }));
    }

    /// The next live event on the tap: its number and the Router's frame.
    pub async fn next_live_event(&mut self) -> (u64, String) {
        self.expect("a live event", |output| match output {
            GatewayOutput::LiveEvent { event, frame } => Some((
                event.0,
                String::from_utf8(frame.as_bytes().to_vec()).unwrap(),
            )),
            _ => None,
        })
        .await
    }

    /// Central revokes person 0's access to workspace 0: the push reaches
    /// the daemon's authority when `daemon_told`, and the Router always.
    pub fn revoke_workspace(&self, daemon_told: bool) {
        let person = self.central.persons[0];
        let change = move |fence: &mut AuthorityFenceState| {
            fence
                .workspace_auth_epochs
                .insert((person, workspace(0)), 2);
        };
        self.router.update_fence(change);
        if daemon_told {
            self.authority.update_fence(change);
        }
    }

    /// The next observation the screen gets; a hang past the guard fails.
    pub async fn next_observation(&self, stream: &mut ObservationStream) -> SessionObservation {
        let mut guard = self
            .guard
            .sleep_until(self.guard.now().after(OUTCOME_LIMIT));
        tokio::select! {
            observation = stream.next() => observation.expect("the observation ended without an ending"),
            () = &mut guard => panic!("no observation"),
        }
    }

    /// The observation's baseline: every history item's bytes until the cut.
    pub async fn baseline(&self, stream: &mut ObservationStream) -> Vec<String> {
        let mut items = Vec::new();
        let mut turn_cut = None;
        loop {
            match self.next_observation(stream).await {
                SessionObservation::History { cursor, record } => {
                    assert!(turn_cut.is_none(), "turn state must seal the history");
                    if let TranscriptEvent::TurnBaseline { open_turn_id } = record.event {
                        assert!(open_turn_id.is_none(), "fixture has no active turn");
                        turn_cut = Some(cursor);
                    } else {
                        items.push(session_item(&record.event));
                    }
                }
                SessionObservation::SnapshotEnd(cursor) => {
                    assert_eq!(turn_cut, Some(cursor));
                    return items;
                }
                other => panic!("not a baseline observation: {other:?}"),
            }
        }
    }

    /// The next saved live item's bytes, past any unsaved pieces.
    pub async fn next_live_item(&self, stream: &mut ObservationStream) -> String {
        loop {
            match self.next_observation(stream).await {
                SessionObservation::Live { record, .. } => return session_item(&record.event),
                SessionObservation::LivePiece { .. } => {}
                other => panic!("not a live item: {other:?}"),
            }
        }
    }
}

/// The Router item a record carries.
pub fn session_item(event: &TranscriptEvent) -> String {
    match event {
        TranscriptEvent::SessionItem { item } => item.as_str().to_owned(),
        other => panic!("not a Router item: {other:?}"),
    }
}
