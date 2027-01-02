//! What the gateway link does when it is told: a dial and its outcome, a
//! lost connection, each turn's commands from the shim (page asks in their
//! admission order, cancels, follows, switches), the clock's tick, and the
//! page and follow machines' effects turned into outputs. A child of
//! `gateway_link`, so it works on the link's own state.

use std::collections::BTreeMap;

use agentstudio_link_core::{
    AskClass, ConnectionEvent, ConnectionState, FollowEffect, FollowMachine, PageAskRefusal,
    PageEffect, PageKind,
};
use agentstudio_link_wire::wire_limits::GATEWAY_PAGE_ASKS_IN_FLIGHT;
use agentstudio_link_wire::{
    ApplicationTag, ConnectionNumber, FollowStart, LinkFrameDecoder, LinkMessage, OfferClass,
    PageQuery, RequestId, RouterReadTool, StreamHeader, StreamKind,
};

use super::{
    ConnectionStreams, GatewayFollow, GatewayLink, GatewayStream, HELD_FLOOR_REFUSALS_MAX,
    HeldPageCommand, HelloState, PageAsk, UpwardSend,
};
use crate::link_transport::{BIDI_STREAM_STEP, LinkTransport, first_local_bidi_stream};
use crate::shim_messages::{GatewayCommand, GatewayOutput};

impl GatewayLink {
    /// Dial the next connection: only after the old one is closed (M5).
    pub fn dial(&mut self) -> Option<ConnectionNumber> {
        self.flush_owed_outputs();
        self.connection
            .apply(ConnectionEvent::DestinationKnown)
            .ok()?;
        match self.connection.state() {
            ConnectionState::Connecting { number } => Some(number),
            _ => None,
        }
    }

    /// The dial failed or timed out before the handshake.
    pub fn dial_failed(&mut self, number: ConnectionNumber) {
        let _ = self
            .connection
            .apply(ConnectionEvent::DialFailed { number });
    }

    /// The dialled connection finished its handshake: open the control
    /// stream and say hello with the wire version and connection number.
    pub fn established(&mut self, number: ConnectionNumber, transport: &mut dyn LinkTransport) {
        if self
            .connection
            .apply(ConnectionEvent::Authenticated { number })
            .is_err()
        {
            return;
        }
        let control = first_local_bidi_stream(transport.is_server());
        let mut streams = ConnectionStreams {
            hello: HelloState::Sent,
            ticket: self.ticket_for(number),
            next_stream: control + BIDI_STREAM_STEP,
            streams: BTreeMap::new(),
            outbound: BTreeMap::new(),
            shutdowns: Vec::new(),
            waiting_commands: std::collections::VecDeque::new(),
        };
        streams
            .streams
            .insert(control, GatewayStream::Control(LinkFrameDecoder::new()));
        transport.set_urgency(control, OfferClass::Control.quiche_urgency());
        self.connections.insert(number, streams);
        self.queue_frames(
            number,
            control,
            &[
                LinkMessage::StreamOpen(StreamHeader {
                    application: ApplicationTag::Sessions,
                    kind: StreamKind::Control,
                }),
                LinkMessage::Hello,
            ],
            false,
        );
        let now = self.now();
        let controls = self.controls;
        if let Some(follow) = self.follow.as_mut() {
            let effect = follow.machine.on_connected();
            // The two wrong builds V6 forces to fail: each takes a stale
            // position as if it were a new witnessed baseline.
            let wrong_position = if controls.resume_from_daemon_position {
                Some(follow.machine.last_handed())
            } else if controls.resume_from_pre_loss_witness {
                Some(follow.machine.witnessed())
            } else {
                None
            };
            match wrong_position {
                Some(position) => {
                    let history = follow.machine.history();
                    let effect = follow.machine.on_baseline_witnessed(history, position, now);
                    self.follow_effect(effect);
                }
                None => self.emit(GatewayOutput::Follow(effect)),
            }
        }
    }

    /// The connection closed, went idle or was abandoned.
    pub fn lost(&mut self, number: ConnectionNumber) {
        if self.connection.current() != Some(number) {
            return;
        }
        let _ = self.connection.apply(ConnectionEvent::Lost { number });
        let _ = self.connection.apply(ConnectionEvent::OldClosed { number });
        self.highest_retired = Some(number);
        // A checked page this connection delivered and the screen had no
        // room for yet is let go and asked again: it never leaves under the
        // next connection's number (R33).
        self.pages.link_lost(number);
        let pages = &self.pages;
        self.awaiting_hand_over
            .retain(|request| pages.checked_page_bytes(*request).is_some());
        if let Some(follow) = self.follow.as_mut() {
            follow.machine.on_link_lost();
            follow.stream = None;
            follow.pending_open = None;
        }
        self.emit(GatewayOutput::ConnectionLost { connection: number });
        if !self.controls.without_reconnect_fence {
            self.connections.remove(&number);
        }
    }

    pub(super) fn follow_effect(&mut self, effect: FollowEffect) {
        let open = match effect {
            FollowEffect::OpenAttempt(FollowStart::After { position }) => Some(position),
            FollowEffect::RereadStretch { after } => Some(after),
            _ => None,
        };
        if let (Some(position), Some(follow)) = (open, self.follow.as_mut()) {
            follow.pending_open = Some(position);
        }
        self.emit(GatewayOutput::Follow(effect));
    }

    /// Hands checked pages on, in the order they finished, while the queue
    /// to the screen has room for each. A page that does not fit waits in
    /// its own room, which keeps further pages from starting, so the
    /// gateway stays within its limit however long the screen stops reading
    /// (R14). A page cancelled, expired or let go with its connection while
    /// waiting leaves the line; one whose turn comes at its deadline ends
    /// unshown (R18).
    pub(super) fn hand_over_waiting_pages(&mut self, number: ConnectionNumber) {
        let now = self.now();
        while let Some(&request) = self.awaiting_hand_over.front() {
            match self.pages.checked_page_bytes(request) {
                None => {
                    self.awaiting_hand_over.pop_front();
                }
                Some(bytes) if self.queue_has_room_for(bytes) => {
                    self.awaiting_hand_over.pop_front();
                    let effects = self.pages.hand_over(request, now);
                    self.page_effects(number, effects);
                }
                Some(_) => return,
            }
        }
    }

    pub(super) fn page_effects(&mut self, number: ConnectionNumber, effects: Vec<PageEffect>) {
        for effect in effects {
            match effect {
                PageEffect::Publish { request, page } => {
                    self.count_publication(request);
                    self.forget_request(request);
                    self.emit(GatewayOutput::PagePublished {
                        request,
                        connection: number,
                        page,
                    });
                }
                PageEffect::Ended { request, end } => {
                    self.forget_request(request);
                    self.emit(GatewayOutput::PageEnded { request, end });
                }
                PageEffect::ShutdownRead(stream) => {
                    if let Some(streams) = self.connections.get_mut(&stream.connection) {
                        streams
                            .streams
                            .insert(stream.stream_id, GatewayStream::Abandoned);
                        streams.shutdowns.push(stream.stream_id);
                    }
                }
                PageEffect::ConnectionStuck => {
                    self.push_command(GatewayCommand::AbandonConnection);
                }
                PageEffect::AskRefused { request, reason } => {
                    self.emit(GatewayOutput::PageAskRefused { request, reason });
                }
                PageEffect::Accepted | PageEffect::Refused => {}
            }
        }
    }

    /// One turn on the current connection: commands, starts, writes,
    /// shutdowns, released streams and the clock. `local_wake` is true when
    /// this turn was woken locally (no packet); the adapter's own wake then
    /// reads streams whose room has returned (A11).
    pub fn turn(
        &mut self,
        number: ConnectionNumber,
        transport: &mut dyn LinkTransport,
        local_wake: bool,
    ) {
        // What the link still owes the screen goes first, before anything
        // new is read, handed on or ended this turn, and even on a turn for
        // a connection already lost: a held loss or ending never waits for
        // the next connection (R17, R18).
        self.deliver_owed_outputs();
        if self.connection.current() != Some(number) {
            return;
        }
        self.run_commands(number);
        if self.settle_if_retired(number, transport) {
            return;
        }
        if local_wake && !self.controls.without_local_wake {
            self.read(number, transport, false);
        }
        // Deadlines first: a waiting page whose deadline has come ends here
        // and is never handed on below (R18).
        self.tick(number);
        // The read and the tick may have asked to abandon the connection (a
        // follow stream reset or finished with no ending, a stuck page, a
        // silent follow attempt): it is let go in this turn, not left for a
        // wake that may never come.
        self.run_commands(number);
        if self.settle_if_retired(number, transport) {
            return;
        }
        self.hand_over_waiting_pages(number);
        self.open_command_streams(number, transport);
        self.start_pages(number, transport);
        self.open_follow(number, transport);
        self.apply_shutdowns(number, transport);
        self.release_gone_streams(number, transport);
        self.flush(number, transport);
        self.update_tracked();
    }

    /// When a command in this turn retired `number`, settles it and returns
    /// true: nothing more starts on it (M5), and what it had already
    /// delivered is dropped and counted before the binding closes it (R33).
    fn settle_if_retired(
        &mut self,
        number: ConnectionNumber,
        transport: &mut dyn LinkTransport,
    ) -> bool {
        if self.connection.current() == Some(number) {
            return false;
        }
        if !self.controls.without_reconnect_fence {
            self.drop_stale(transport);
        }
        self.update_tracked();
        true
    }

    /// Takes one page ask, or hands it back when it is at the floor and the
    /// most floor refusals are already held: its refusal is owed, so it
    /// waits until the screen takes them (R14, R17).
    fn take_ask(&mut self, number: ConnectionNumber, request: PageAsk) -> Result<(), PageAsk> {
        let id = request.id();
        if self.version < request.min_wire_version() {
            self.emit(GatewayOutput::PageEnded {
                request: id,
                end: agentstudio_link_wire::PageEnd::Refused {
                    reason: agentstudio_link_wire::PageRefusalReason::BadRequest,
                },
            });
            return Ok(());
        }
        // The number is classified before the asks in flight are counted: a
        // replay stays silent and a number at the floor is told why, however
        // many asks are in flight.
        match self.pages.classify_ask(id) {
            AskClass::AtOrBelowFloor if self.floor_refusals_held() >= HELD_FLOOR_REFUSALS_MAX => {
                return Err(request);
            }
            AskClass::Fresh if self.page_asks_in_flight() >= GATEWAY_PAGE_ASKS_IN_FLIGHT => {
                // Not taken, so it is owed no ending: the endings the link
                // holds stay bounded (R14).
                self.emit(GatewayOutput::PageAskRefused {
                    request: id,
                    reason: PageAskRefusal::AsksInFlight,
                });
                return Ok(());
            }
            AskClass::Fresh | AskClass::Replay | AskClass::AtOrBelowFloor => {}
        }
        // A Router call counts as the kind of read it is: a newer search
        // stops the older one whichever way it was asked (R30).
        let kind = match &request {
            PageAsk::Start(..) => PageKind::Inspect,
            PageAsk::Session(request) => match request.query {
                PageQuery::History { .. }
                | PageQuery::RouterCall {
                    tool: RouterReadTool::Page,
                    ..
                } => PageKind::History,
                PageQuery::Search { .. }
                | PageQuery::RouterCall {
                    tool: RouterReadTool::Search,
                    ..
                } => PageKind::Search,
                PageQuery::Inspect { .. }
                | PageQuery::RouterCall {
                    tool:
                        RouterReadTool::Inspect
                        | RouterReadTool::WaitingApprovals
                        | RouterReadTool::Capabilities
                        | RouterReadTool::StartOptions
                        | RouterReadTool::AccountOptions
                        | RouterReadTool::FilesFind,
                    ..
                } => PageKind::Inspect,
            },
        };
        let effects = self.pages.ask(id, kind, self.now());
        // Only an accepted ask installs its body: a refused duplicate never
        // replaces what a retry replays (R9), and an ask refused with a
        // reason opens nothing.
        if effects.last() == Some(&PageEffect::Accepted) {
            self.requests.insert(id, request);
        }
        self.page_effects(number, effects);
        Ok(())
    }

    fn cancel_page(&mut self, number: ConnectionNumber, id: RequestId) {
        let effects = self.pages.cancel(id, self.now());
        self.page_effects(number, effects);
    }

    /// Runs the page commands held back, in order, until an ask at the floor
    /// still finds no room among the refusals held.
    fn run_held_page_commands(&mut self, number: ConnectionNumber) {
        while let Some(held) = self.held_page_commands.pop_front() {
            match held {
                HeldPageCommand::Ask(request) => {
                    if let Err(request) = self.take_ask(number, request) {
                        self.held_page_commands
                            .push_front(HeldPageCommand::Ask(request));
                        return;
                    }
                }
                HeldPageCommand::Cancel(id) => self.cancel_page(number, id),
            }
        }
    }

    /// True when an ask for `id` is still held back and has opened nothing:
    /// a request the page machine holds open is never a held ask, whatever
    /// the held line names.
    fn ask_is_held(&self, id: RequestId) -> bool {
        !self.pages.open_requests().any(|open| open == id)
            && self
                .held_page_commands
                .iter()
                .any(|held| matches!(held, HeldPageCommand::Ask(request) if request.id() == id))
    }

    fn run_commands(&mut self, number: ConnectionNumber) {
        let now = self.now();
        self.run_held_page_commands(number);
        while let Some(command) = self.commands.pop_front() {
            match command {
                // Page asks keep their admission order: behind one held
                // back, the next waits too. A replay of a request already
                // asked does not: it opens nothing and stays silent, so it
                // has no order to keep, and it never stands in the held line
                // where a cancel of its open request would follow it.
                GatewayCommand::RequestPage(request)
                    if !self.held_page_commands.is_empty()
                        && !matches!(
                            self.pages.classify_ask(request.request_id),
                            AskClass::Replay
                        ) =>
                {
                    self.held_page_commands
                        .push_back(HeldPageCommand::Ask(PageAsk::Session(request)));
                }
                GatewayCommand::RequestStartOptions {
                    request_id,
                    arguments,
                } => {
                    let ask = PageAsk::Start(request_id, arguments);
                    if !self.held_page_commands.is_empty()
                        && !matches!(self.pages.classify_ask(request_id), AskClass::Replay)
                    {
                        self.held_page_commands.push_back(HeldPageCommand::Ask(ask));
                    } else if let Err(ask) = self.take_ask(number, ask) {
                        self.held_page_commands.push_back(HeldPageCommand::Ask(ask));
                    }
                }
                GatewayCommand::RequestPage(request) => {
                    if let Err(request) = self.take_ask(number, PageAsk::Session(request)) {
                        self.held_page_commands
                            .push_back(HeldPageCommand::Ask(request));
                    }
                }
                // A cancel never waits behind the asks held back: a page
                // already asked lets go of its stream, room and source read
                // now (R9). Only a cancel of an ask still held keeps its
                // place after that ask, which has opened nothing.
                GatewayCommand::CancelPage(id) if self.ask_is_held(id) => {
                    self.held_page_commands
                        .push_back(HeldPageCommand::Cancel(id));
                }
                GatewayCommand::CancelPage(id) => self.cancel_page(number, id),
                GatewayCommand::OpenFollow {
                    session,
                    after,
                    focus,
                } => {
                    let (machine, effect) =
                        FollowMachine::after_baseline(session.history, after, now);
                    // The follow it replaces, for this session or another,
                    // lets go of its stream now: nothing more from it reaches
                    // the new follow (one live, one closing).
                    if let Some(old) = self.follow.take() {
                        self.retire_follow_stream(old.stream);
                    }
                    self.follow = Some(GatewayFollow {
                        session,
                        focus,
                        machine,
                        stream: None,
                        paused: false,
                        pending_open: None,
                    });
                    self.follow_effect(effect);
                }
                // Stopping the follow stream for reading tells the daemon, which cancels
                // the upstream follow behind it (R6).
                GatewayCommand::CloseFollow => {
                    if let Some(old) = self.follow.take() {
                        self.retire_follow_stream(old.stream);
                    }
                }
                GatewayCommand::Switch(focus) => {
                    self.focus = Some(focus.clone());
                    let control = self.connections.get(&number).and_then(|streams| {
                        streams.streams.iter().find_map(|(id, stream)| {
                            matches!(stream, GatewayStream::Control(_)).then_some(*id)
                        })
                    });
                    if let Some(control) = control {
                        self.queue_frames(number, control, &[LinkMessage::Switch(focus)], false);
                    }
                }
                GatewayCommand::PausePageReading(id) => {
                    self.paused_pages.insert(id);
                }
                GatewayCommand::ResumePageReading(id) => {
                    self.paused_pages.remove(&id);
                }
                GatewayCommand::PauseFollowReading => {
                    if let Some(follow) = self.follow.as_mut() {
                        follow.paused = true;
                    }
                }
                GatewayCommand::ResumeFollowReading => {
                    if let Some(follow) = self.follow.as_mut() {
                        follow.paused = false;
                    }
                }
                GatewayCommand::Witness(answer) => {
                    if let Some(follow) = self.follow.as_mut() {
                        follow.machine.on_witness(answer);
                    }
                }
                GatewayCommand::ReportLost => {
                    if let Some(follow) = self.follow.as_mut() {
                        follow.machine.on_report_lost();
                    }
                }
                GatewayCommand::BaselineWitnessed { history, cut } => {
                    if let Some(follow) = self.follow.as_mut() {
                        let effect = follow.machine.on_baseline_witnessed(history, cut, now);
                        self.follow_effect(effect);
                    }
                }
                GatewayCommand::AbandonConnection => {
                    self.lost(number);
                    return;
                }
                GatewayCommand::RefreshWorkspaceTicket(ticket) => {
                    self.refresh_ticket(number, ticket);
                }
                GatewayCommand::SendCommandCall { connection, call } => {
                    self.hold_command_send(number, connection, UpwardSend::Call(call));
                }
                GatewayCommand::SendCommandPiece { connection, piece } => {
                    self.hold_command_send(number, connection, UpwardSend::Piece(piece));
                }
                GatewayCommand::RetireCommandCall {
                    connection,
                    request,
                } => self.retire_command_call(number, connection, request),
            }
        }
    }

    fn tick(&mut self, number: ConnectionNumber) {
        let now = self.now();
        let effects = self.pages.on_tick(now);
        self.page_effects(number, effects);
        let effect = self
            .follow
            .as_mut()
            .and_then(|follow| follow.machine.on_tick(now));
        if let Some(effect) = effect {
            if effect == FollowEffect::AttemptSilent {
                self.push_command(GatewayCommand::AbandonConnection);
            }
            self.follow_effect(effect);
        }
    }
}
