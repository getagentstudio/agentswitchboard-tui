//! One V15 run: daemons with real ML-DSA-65 TLS identities on stock
//! tokio-quiche over loopback UDP, the gateway dialling through Central's
//! introduction, and the steps the cases share.
//!
//! The link's time, monotonic and UTC, is one `ManualLinkClock` the case
//! moves; record and ticket expiry happen only when the case advances it.
//! The guard clock here only bounds a wait so a hang fails; nothing waits
//! on it to pass.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agentstudio_link_core::{AuthorityFenceState, DirectoryFeedEvent, PeerIdentityRecord};
use agentstudio_link_quiche::{
    DaemonAuthority, DaemonCommand, DaemonHandle, GatewayCommand, GatewayHandle, GatewayOutput,
    GatewayOutputs, IntroducedDial, LinkClock, ManualLinkClock, MlDsa65DaemonIdentity,
    NegativeControls, PeerDirectory, PeerError, SourceEvent, TokioLinkClock, UNREAD_UNIX_ORIGIN_MS,
    WindowProfile, connect_gateway_introduced, start_daemon,
};
use agentstudio_link_wire::{
    EventNumber, PageEnd, PageQuery, PageRange, PageRequest, RequestId, ScreenFocus, SessionRef,
    SwitchNumber, WorkspaceTicketBytes,
};
use workspace_capability_ticket::WorkspaceId;

use crate::hand_over_interposer::{HandOverInterposer, start_interposed_daemon};
use crate::v15_harness::{Central, UTC_START_MS, V15Router, live_frame, workspace};

/// The longest one expected outcome may take on loopback. A reset that ends
/// the connection takes just over 10 s here, so the guard sits well past it.
const OUTCOME_LIMIT: Duration = Duration::from_secs(20);
const CONDITION_POLL: Duration = Duration::from_millis(10);

pub fn session(name: &str) -> SessionRef {
    SessionRef {
        session_id: name.to_owned(),
        history: 1,
    }
}

pub fn screen(name: &str) -> ScreenFocus {
    ScreenFocus {
        switch_number: SwitchNumber(1),
        session: session(name),
    }
}

pub fn newest_page(request: u64, session_name: &str) -> PageRequest {
    PageRequest {
        request_id: RequestId(request),
        session: session(session_name),
        query: PageQuery::History {
            range: PageRange::Newest { max_items: 8 },
        },
        focus: screen(session_name),
    }
}

/// The Router every case starts from: `s-granted` in workspace 0.
pub fn router() -> V15Router {
    V15Router::new().with_session("s-granted", workspace(0))
}

/// One daemon serving the machine under one identity generation.
pub struct IntroducedDaemon {
    pub handle: DaemonHandle,
    pub authority: DaemonAuthority,
    pub router: Arc<Mutex<V15Router>>,
    pub address: SocketAddr,
    pub identity: MlDsa65DaemonIdentity,
    pub generation: u64,
    _identity_dir: tempfile::TempDir,
}

impl IntroducedDaemon {
    pub async fn start(
        central: &Central,
        clock: Arc<dyn LinkClock>,
        generation: u64,
        router: V15Router,
        controls: NegativeControls,
    ) -> Self {
        Self::start_listening(central, clock, generation, router, controls, None).await
    }

    /// A daemon whose every transport call goes through `interposer`.
    async fn start_listening(
        central: &Central,
        clock: Arc<dyn LinkClock>,
        generation: u64,
        mut router: V15Router,
        controls: NegativeControls,
        interposer: Option<&HandOverInterposer>,
    ) -> Self {
        let identity_dir = tempfile::tempdir().unwrap();
        let identity = MlDsa65DaemonIdentity::generate(identity_dir.path(), "link-daemon").unwrap();
        let authority = DaemonAuthority::new(
            clock.clone(),
            central.machine,
            central.organization,
            central.key_set(),
            central.fence(generation),
        );
        router.checks = Some(central.router_checks(clock.clone()));
        let router = Arc::new(Mutex::new(router));
        let handle = DaemonHandle::new_with_authority(
            router.clone(),
            controls,
            authority.clone(),
            generation,
        );
        let address = match interposer {
            None => {
                start_daemon(
                    "127.0.0.1:0".parse().unwrap(),
                    WindowProfile::Narrow,
                    handle.clone(),
                    identity.tls_files(),
                    clock,
                )
                .await
                .unwrap()
                .local_addr
            }
            Some(interposer) => {
                start_interposed_daemon(
                    handle.clone(),
                    identity.tls_files(),
                    clock,
                    authority.clone(),
                    interposer,
                )
                .await
            }
        };
        Self {
            handle,
            authority,
            router,
            address,
            identity,
            generation,
            _identity_dir: identity_dir,
        }
    }

    /// Reads that reached the Router at all.
    pub fn attempted_reads(&self) -> u64 {
        self.router.lock().unwrap().attempted_reads
    }

    pub fn record(&self, central: &Central) -> PeerIdentityRecord {
        central.record(
            self.identity.raw_public_key(),
            self.generation,
            self.address,
        )
    }

    /// Central pushes a fence change to this daemon and its Router alike.
    pub fn update_fences(&self, change: impl Fn(&mut AuthorityFenceState)) {
        if let Some(checks) = self.router.lock().unwrap().checks.as_mut() {
            change(&mut checks.fence);
        }
        self.authority.update_fence(change);
    }

    pub fn live(&self, session_name: &str, event: u64, len: usize) {
        self.handle.send(DaemonCommand::Live {
            session: session(session_name),
            event: SourceEvent {
                event: EventNumber(event),
                frame: live_frame(event, len),
            },
        });
    }
}

/// The gateway end: its handle, the screen's outputs and its directory.
pub struct GatewayEnd {
    pub handle: GatewayHandle,
    pub outputs: GatewayOutputs,
    pub directory: PeerDirectory,
    guard: TokioLinkClock,
}

impl GatewayEnd {
    pub fn new(clock: Arc<dyn LinkClock>) -> Self {
        let (handle, outputs) = GatewayHandle::new(clock, NegativeControls::none());
        Self {
            handle,
            outputs,
            directory: PeerDirectory::new(),
            guard: TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS),
        }
    }

    pub fn publish_snapshot(&self, cursor: u64, records: Vec<PeerIdentityRecord>) {
        self.directory
            .apply(DirectoryFeedEvent::Snapshot { cursor, records })
            .unwrap();
    }

    pub async fn dial(
        &self,
        central: &Central,
        ticket: WorkspaceTicketBytes,
    ) -> Result<IntroducedDial, PeerError> {
        connect_gateway_introduced(
            &self.handle,
            &self.directory,
            central.machine,
            ticket,
            WindowProfile::Narrow,
        )
        .await
    }

    /// The first output `pick` accepts; `pick` sees every output before it.
    /// A hang past the guard fails.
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
                output = self.outputs.recv() => output.expect("the gateway's outputs stay open"),
                () = &mut guard => panic!("no output: {what}"),
            };
            if let Some(found) = pick(&output) {
                return found;
            }
        }
    }

    /// Waits until `condition` holds; a hang past the guard fails.
    pub async fn wait_until(&self, what: &str, condition: impl Fn() -> bool) {
        let deadline = self.guard.now().after(OUTCOME_LIMIT);
        while !condition() {
            assert!(!self.guard.now().has_reached(deadline), "timed out: {what}");
            self.guard
                .sleep_until(self.guard.now().after(CONDITION_POLL))
                .await;
        }
    }

    pub async fn ticket_accepted(&mut self) -> u64 {
        self.expect("the daemon accepted the ticket", |output| match output {
            GatewayOutput::WorkspaceTicketAccepted {
                grant_generation, ..
            } => Some(*grant_generation),
            _ => None,
        })
        .await
    }

    /// Asks a page of `session_name` and returns how it ended (a published
    /// page ends as its own ending).
    pub async fn page_end(&mut self, request: u64, session_name: &str) -> PageEnd {
        self.handle.send(GatewayCommand::RequestPage(newest_page(
            request,
            session_name,
        )));
        self.expect("the page's ending", |output| match output {
            GatewayOutput::PageEnded { request: id, end } if *id == RequestId(request) => {
                Some(end.clone())
            }
            GatewayOutput::PagePublished {
                request: id, page, ..
            } if *id == RequestId(request) => Some(page.end.clone()),
            _ => None,
        })
        .await
    }

    pub async fn live_reached(&mut self, event: u64) {
        self.expect("the live event", |output| match output {
            GatewayOutput::LiveEvent { event: handed, .. } if *handed == EventNumber(event) => {
                Some(())
            }
            _ => None,
        })
        .await;
    }
}

/// One run: Central, the clock, a daemon of identity generation 1 whose
/// record Central published, and the gateway.
pub struct Scene {
    pub central: Central,
    pub clock: ManualLinkClock,
    pub daemon: IntroducedDaemon,
    pub gateway: GatewayEnd,
}

impl Scene {
    pub async fn start(router: V15Router, daemon_controls: NegativeControls) -> Self {
        Self::start_listening(router, daemon_controls, None).await
    }

    /// A run whose daemon's transport calls go through `interposer`.
    pub async fn start_interposed(router: V15Router, interposer: &HandOverInterposer) -> Self {
        Self::start_listening(router, NegativeControls::none(), Some(interposer)).await
    }

    async fn start_listening(
        router: V15Router,
        daemon_controls: NegativeControls,
        interposer: Option<&HandOverInterposer>,
    ) -> Self {
        let central = Central::new();
        let clock = ManualLinkClock::at_unix_ms(UTC_START_MS);
        let shared: Arc<dyn LinkClock> = Arc::new(clock.clone());
        let daemon = IntroducedDaemon::start_listening(
            &central,
            shared.clone(),
            1,
            router,
            daemon_controls,
            interposer,
        )
        .await;
        let gateway = GatewayEnd::new(shared);
        gateway.publish_snapshot(1, vec![daemon.record(&central)]);
        Self {
            central,
            clock,
            daemon,
            gateway,
        }
    }

    /// A ticket for person 0 on `workspaces`, issued now.
    pub fn ticket(&self, workspaces: &[WorkspaceId]) -> WorkspaceTicketBytes {
        self.central.ticket(0, workspaces, self.clock.now_unix_ms())
    }

    pub fn shared_clock(&self) -> Arc<dyn LinkClock> {
        Arc::new(self.clock.clone())
    }

    pub fn clock_now(&self) -> u64 {
        self.clock.now_unix_ms()
    }

    pub fn advance(&self, by_ms: u64) {
        self.clock.advance(Duration::from_millis(by_ms));
    }

    /// Dials with a ticket for workspace 0 and has it accepted.
    pub async fn connected(&mut self) -> IntroducedDial {
        let dial = self
            .gateway
            .dial(&self.central, self.ticket(&[workspace(0)]))
            .await
            .unwrap();
        self.gateway.ticket_accepted().await;
        dial
    }

    /// Opens the follow of `s-granted` and has live event 1 reach the screen.
    pub async fn following(&mut self) {
        self.gateway.handle.send(GatewayCommand::OpenFollow {
            session: session("s-granted"),
            after: EventNumber(0),
            focus: screen("s-granted"),
        });
        let router = self.daemon.router.clone();
        self.gateway
            .wait_until("the Router admitted the follow", || {
                router.lock().unwrap().follow_reads > 0
            })
            .await;
        self.daemon.live("s-granted", 1, 8);
        self.gateway.live_reached(1).await;
    }
}
