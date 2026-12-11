//! Shared harness for the real-socket runs: a scripted source in place of
//! the Router, and a link pair on stock tokio-quiche over loopback UDP.
//! The pair makes the run's one clock and passes it to both ends and to the
//! source; every timestamp, deadline and wait here is on that clock.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agentstudio_link_core::LinkInstant;
use agentstudio_link_quiche::{
    CommandAnswer, CommandKey, DaemonHandle, EffectiveQuicheConfigReceipt, GatewayCommand,
    GatewayHandle, GatewayOutput, GatewayOutputs, LinkClock, NegativeControls, ScriptedSource,
    SourceEvent, SourcePage, TlsIdentityFiles, TokioLinkClock, UNREAD_UNIX_ORIGIN_MS,
    WindowProfile, connect_gateway, start_daemon, write_tls_identity,
};
use agentstudio_link_wire::{
    CommandCall, CommandPiece, CommandWireOutcome, EventNumber, PageEnd, PageQuery, PageRange,
    PageRequest, RequestId, RouterFrame, RouterReply, ScreenFocus, SessionRef, SwitchNumber,
    WorkspaceTicketBytes,
};

use agentstudio_link_wire::wire_limits::{
    DAEMON_TRACKED_MEMORY_BYTES, GATEWAY_TRACKED_MEMORY_BYTES,
};

use crate::shaped_relay::{Relay, Shape};

/// How long any single expected outcome may take on loopback before the
/// run counts it as not arriving.
pub const OUTCOME_LIMIT: Duration = Duration::from_secs(10);

/// How often `wait_until` checks its condition.
const CONDITION_POLL: Duration = Duration::from_millis(10);

pub fn session(name: &str) -> SessionRef {
    SessionRef {
        session_id: name.to_owned(),
        history: 1,
    }
}

pub fn focus(number: u64, name: &str) -> ScreenFocus {
    ScreenFocus {
        switch_number: SwitchNumber(number),
        session: session(name),
    }
}

/// A deterministic item: its bytes name the session, request and index.
pub fn item(seed: u64, len: usize) -> RouterFrame {
    let bytes = (0..len)
        .map(|index| u8::try_from(seed.wrapping_mul(31).wrapping_add(index as u64) % 251).unwrap())
        .collect();
    RouterFrame::new(bytes).unwrap()
}

pub fn newest_page(request: u64, session_name: &str, screen: &ScreenFocus) -> PageRequest {
    PageRequest {
        request_id: RequestId(request),
        session: session(session_name),
        query: PageQuery::History {
            range: PageRange::Newest { max_items: 64 },
        },
        focus: screen.clone(),
    }
}

/// The scripted Router: pages by item sizes, reads and cancels counted.
#[derive(Default)]
pub struct ScriptedSessions {
    pub page_items: BTreeMap<String, Vec<usize>>,
    pub page_endings: BTreeMap<String, PageEnd>,
    /// Sessions whose page bytes the harness writes raw.
    pub raw_sessions: Vec<String>,
    pub reads: Vec<RequestId>,
    pub read_at: BTreeMap<RequestId, LinkInstant>,
    pub cancelled: Vec<RequestId>,
    pub cancelled_at: BTreeMap<RequestId, LinkInstant>,
    /// The run's one clock, given by the link pair this source serves.
    pub clock: Option<Arc<dyn LinkClock>>,
    /// Every command call and stage piece the daemon handed over (M4), in
    /// the order it handed them.
    pub commands: Vec<(CommandKey, ScriptedCommand)>,
    /// When set, every command is answered later, by the case, with
    /// `DaemonCommand::AnswerCommand`; otherwise at once with `answered`.
    pub commands_answer_later: bool,
}

/// One command message as the scripted Router received it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptedCommand {
    Call(CommandCall),
    Piece(CommandPiece),
}

/// The scripted Router's reply to the call numbered `request`.
pub fn answered(request: RequestId) -> CommandWireOutcome {
    let reply = format!("{{\"kind\":\"answered\",\"call\":{}}}", request.0);
    CommandWireOutcome::Answered(RouterReply::new(reply.into_bytes()).unwrap())
}

impl ScriptedSessions {
    fn now(&self) -> LinkInstant {
        self.clock
            .as_ref()
            .expect("the link pair gives its source the run's clock")
            .now()
    }

    pub fn with_page(mut self, session_name: &str, item_sizes: Vec<usize>) -> Self {
        self.page_items.insert(session_name.to_owned(), item_sizes);
        self
    }

    pub fn expected_items(&self, session_name: &str, request: RequestId) -> Vec<RouterFrame> {
        self.page_items
            .get(session_name)
            .map(|sizes| {
                sizes
                    .iter()
                    .enumerate()
                    .map(|(index, size)| item(request.0 * 1000 + index as u64, *size))
                    .collect()
            })
            .unwrap_or_default()
    }
}

impl ScriptedSource for ScriptedSessions {
    fn read_page(&mut self, request: &PageRequest) -> SourcePage {
        self.reads.push(request.request_id);
        let now = self.now();
        self.read_at.insert(request.request_id, now);
        if self.raw_sessions.contains(&request.session.session_id) {
            let mut page = SourcePage::ending(PageEnd::Cancelled);
            page.raw_bytes_follow = true;
            return page;
        }
        if let Some(end) = self.page_endings.get(&request.session.session_id) {
            return SourcePage::ending(end.clone());
        }
        let items = self.expected_items(&request.session.session_id, request.request_id);
        SourcePage::whole(items, 100)
    }

    fn cancel_read(&mut self, request: RequestId) {
        self.cancelled.push(request);
        let now = self.now();
        self.cancelled_at.insert(request, now);
    }

    fn follow_from(&mut self, _session: &SessionRef, _after: EventNumber) -> Vec<SourceEvent> {
        Vec::new()
    }

    fn call_command_on(
        &mut self,
        command: CommandKey,
        call: &CommandCall,
        _ticket: Option<&WorkspaceTicketBytes>,
    ) -> CommandAnswer {
        self.commands
            .push((command, ScriptedCommand::Call(call.clone())));
        self.command_answer(command)
    }

    fn append_stage_piece_on(
        &mut self,
        command: CommandKey,
        piece: &CommandPiece,
        _ticket: Option<&WorkspaceTicketBytes>,
    ) -> CommandAnswer {
        self.commands
            .push((command, ScriptedCommand::Piece(piece.clone())));
        self.command_answer(command)
    }
}

impl ScriptedSessions {
    fn command_answer(&self, command: CommandKey) -> CommandAnswer {
        if self.commands_answer_later {
            CommandAnswer::Later
        } else {
            CommandAnswer::Now(answered(command.request))
        }
    }
}

/// Native resident memory of a process, in bytes, read with `ps`.
pub fn native_rss_bytes(pid: u32) -> Option<u64> {
    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    let kib: u64 = String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .ok()?;
    Some(kib * 1024)
}

/// Both ends of one link on loopback.
pub struct LinkPair {
    pub gateway: GatewayHandle,
    pub outputs: GatewayOutputs,
    pub daemon: DaemonHandle,
    pub source: Arc<Mutex<ScriptedSessions>>,
    pub receipt: EffectiveQuicheConfigReceipt,
    pub daemon_addr: std::net::SocketAddr,
    pub relay: Option<Relay>,
    pub profile: WindowProfile,
    clock: Arc<dyn LinkClock>,
    _identity_dir: tempfile::TempDir,
}

impl LinkPair {
    pub async fn start(
        source: ScriptedSessions,
        profile: WindowProfile,
        gateway_controls: NegativeControls,
        daemon_controls: NegativeControls,
    ) -> Self {
        Self::start_on(source, profile, gateway_controls, daemon_controls, None).await
    }

    /// As `start`, with the gateway dialling through a relay slowed by
    /// `shape` when `path` is `Some`.
    pub async fn start_on(
        source: ScriptedSessions,
        profile: WindowProfile,
        gateway_controls: NegativeControls,
        daemon_controls: NegativeControls,
        path: Option<Option<Shape>>,
    ) -> Self {
        let identity_dir = tempfile::tempdir().unwrap();
        let identity: TlsIdentityFiles = write_tls_identity(identity_dir.path()).unwrap();
        // The run's one clock, made here and passed to both ends and to the
        // source.
        let clock: Arc<dyn LinkClock> =
            Arc::new(TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS));
        let source = Arc::new(Mutex::new(ScriptedSessions {
            clock: Some(clock.clone()),
            ..source
        }));
        let daemon = DaemonHandle::new(source.clone(), daemon_controls);
        let server = start_daemon(
            "127.0.0.1:0".parse().unwrap(),
            profile,
            daemon.clone(),
            &identity,
            clock.clone(),
        )
        .await
        .unwrap();
        let (gateway, outputs) = GatewayHandle::new(clock.clone(), gateway_controls);
        let relay = match path {
            Some(shape) => Some(Relay::start(server.local_addr, shape).await),
            None => None,
        };
        let dial_to = relay
            .as_ref()
            .map_or(server.local_addr, |relay| relay.local_addr);
        let (_, receipt) = connect_gateway(&gateway, dial_to, profile).await.unwrap();
        assert_eq!(
            receipt, server.receipt,
            "both ends record the same settings"
        );
        Self {
            gateway,
            outputs,
            daemon,
            source,
            receipt,
            daemon_addr: server.local_addr,
            relay,
            profile,
            clock,
            _identity_dir: identity_dir,
        }
    }

    /// The run's one clock, shared by both ends and the source.
    pub fn clock(&self) -> &dyn LinkClock {
        &*self.clock
    }

    /// Time on the run's clock since `start`.
    pub fn elapsed_since(&self, start: LinkInstant) -> Duration {
        Duration::from_millis(
            self.clock
                .now()
                .as_millis()
                .saturating_sub(start.as_millis()),
        )
    }

    /// Dials the gateway's next connection to `address`.
    pub async fn dial_again(&self, address: std::net::SocketAddr) {
        connect_gateway(&self.gateway, address, self.profile)
            .await
            .unwrap();
    }

    pub async fn published(&mut self, id: u64) -> Option<agentstudio_link_wire::CheckedPage> {
        self.expect(|output| match output {
            GatewayOutput::PagePublished { request, page, .. } if *request == RequestId(id) => {
                Some(page.clone())
            }
            _ => None,
        })
        .await
    }

    pub async fn ended(&mut self, id: u64) -> Option<PageEnd> {
        self.expect(|output| match output {
            GatewayOutput::PageEnded { request, end } if *request == RequestId(id) => {
                Some(end.clone())
            }
            _ => None,
        })
        .await
    }

    pub fn send(&self, command: GatewayCommand) {
        self.gateway.send(command);
    }

    /// Waits for the first output `pick` accepts, within the outcome limit.
    pub async fn expect<T>(
        &mut self,
        mut pick: impl FnMut(&GatewayOutput) -> Option<T>,
    ) -> Option<T> {
        let mut limit = self
            .clock
            .sleep_until(self.clock.now().after(OUTCOME_LIMIT));
        loop {
            let output = tokio::select! {
                output = self.outputs.recv() => output?,
                () = &mut limit => return None,
            };
            if let Some(found) = pick(&output) {
                return Some(found);
            }
        }
    }

    /// Waits until `condition` holds, checking every 10 ms, within the limit.
    pub async fn wait_until(&self, what: &str, condition: impl Fn(&Self) -> bool) {
        self.wait_until_checking_every(what, CONDITION_POLL, condition)
            .await;
    }

    /// Waits until `condition` holds, checking every `poll` on the run's
    /// clock, within the outcome limit.
    pub async fn wait_until_checking_every(
        &self,
        what: &str,
        poll: Duration,
        condition: impl Fn(&Self) -> bool,
    ) {
        let deadline = self.clock.now().after(OUTCOME_LIMIT);
        while !condition(self) {
            assert!(!self.clock.now().has_reached(deadline), "timed out: {what}");
            self.clock.sleep_until(self.clock.now().after(poll)).await;
        }
    }

    pub async fn follow_open(&self) {
        self.wait_until("the daemon opened the follow", |pair| {
            pair.daemon.stats().follows_opened > 0
        })
        .await;
    }

    pub async fn reads_started(&self, requests: &[RequestId]) {
        self.wait_until("the scripted source started the reads", |pair| {
            let reads = pair.source.lock().unwrap().reads.clone();
            requests.iter().all(|request| reads.contains(request))
        })
        .await;
    }

    pub async fn hello_accepted(&mut self) {
        let accepted = self
            .expect(|output| matches!(output, GatewayOutput::HelloAccepted { .. }).then_some(()))
            .await;
        assert!(accepted.is_some(), "the daemon accepted the hello");
    }

    /// True once the transport accepted as much of these pages as the
    /// windows allow: each page's stream window, or the connection window if
    /// that binds first, less what the control stream used. The daemon is
    /// then blocked until the gateway reads.
    pub fn window_filled(&self, requests: &[RequestId]) -> bool {
        let accepted = self.daemon.stats().history_bytes_accepted;
        let total: u64 = requests
            .iter()
            .filter_map(|request| accepted.get(request))
            .sum();
        let pages = u64::try_from(requests.len()).unwrap();
        let blocked_at = (pages * self.profile.stream_window_bytes())
            .min(self.profile.connection_window_bytes());
        total + CONTROL_BYTES_BESIDE_PAGES >= blocked_at
    }
}

/// Connection-window bytes the daemon's control stream may already have
/// used (its hello answer) beside the pages' history.
const CONTROL_BYTES_BESIDE_PAGES: u64 = 1024;

/// Both ends stayed within their tracked memory limits (A6); prints the
/// peaks and this process's native RSS beside them.
pub fn assert_memory(pair: &LinkPair) {
    let gateway = pair.gateway.stats();
    let daemon = pair.daemon.stats();
    println!(
        "tracked link memory: gateway peak {} B (limit {}), daemon peak {} B (limit {}); \
         native RSS of this process (both ends) {:?} B",
        gateway.peak_tracked_bytes,
        GATEWAY_TRACKED_MEMORY_BYTES,
        daemon.peak_tracked_bytes,
        DAEMON_TRACKED_MEMORY_BYTES,
        native_rss_bytes(std::process::id())
    );
    assert!(gateway.peak_tracked_bytes <= GATEWAY_TRACKED_MEMORY_BYTES);
    assert!(daemon.peak_tracked_bytes <= DAEMON_TRACKED_MEMORY_BYTES);
}
