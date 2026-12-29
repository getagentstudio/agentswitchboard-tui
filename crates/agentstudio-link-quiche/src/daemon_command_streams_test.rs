//! Run both link owners through the stream seam, with no sockets or clock advances.
use super::*;
use crate::{
    DaemonCommand, GatewayCommand, GatewayLink, ManualLinkClock, NegativeControls, SourceEvent,
    SourcePage, TransportError,
};
use agentstudio_link_wire::{EventNumber, PageRequest, StagePieceBytes, WorkspaceTicketBytes};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

#[derive(Default)]
struct Endpoint {
    server: bool,
    incoming: BTreeMap<u64, (Vec<u8>, bool)>,
    outgoing: BTreeMap<u64, (Vec<u8>, bool)>,
    stops: BTreeSet<u64>,
    stopped: BTreeSet<u64>,
    ended: BTreeSet<u64>,
}
impl Endpoint {
    fn transfer(&mut self, peer: &mut Self) {
        peer.incoming.append(&mut self.outgoing);
        peer.stopped.append(&mut self.stops);
    }
}
impl LinkTransport for Endpoint {
    fn is_server(&self) -> bool {
        self.server
    }
    fn peer_streams_left(&self) -> u64 {
        100
    }
    fn stream_send(&mut self, id: u64, bytes: &[u8], fin: bool) -> Result<usize, TransportError> {
        if self.stopped.contains(&id) {
            return Err(TransportError::Stopped);
        }
        let entry = self.outgoing.entry(id).or_default();
        entry.0.extend(bytes);
        entry.1 = fin;
        Ok(bytes.len())
    }
    fn stream_recv(&mut self, id: u64, out: &mut [u8]) -> Result<(usize, bool), TransportError> {
        let (bytes, fin) = self.incoming.remove(&id).ok_or(TransportError::Done)?;
        out[..bytes.len()].copy_from_slice(&bytes);
        if fin {
            self.ended.insert(id);
        }
        Ok((bytes.len(), fin))
    }
    fn readable(&mut self) -> Vec<u64> {
        self.incoming.keys().copied().collect()
    }
    fn stream_capacity(&mut self, id: u64) -> Result<usize, TransportError> {
        if self.stopped.contains(&id) {
            Err(TransportError::Stopped)
        } else {
            Ok(65536)
        }
    }
    fn set_urgency(&mut self, _: u64, _: u8) {}
    fn shutdown_read(&mut self, id: u64) {
        self.stops.insert(id);
        self.ended.insert(id);
    }
    fn reset_write(&mut self, id: u64) {
        self.ended.insert(id);
    }
    fn stream_gone(&self, id: u64) -> bool {
        self.ended.contains(&id)
    }
}

#[derive(Default)]
struct DelayedAppend(Option<CommandKey>);
impl ScriptedSource for DelayedAppend {
    fn read_page(&mut self, _: &PageRequest) -> SourcePage {
        panic!("unexpected read")
    }
    fn cancel_read(&mut self, _: RequestId) {
        panic!("unexpected read cancellation")
    }
    fn follow_from(&mut self, _: &SessionRef, _: EventNumber) -> Vec<SourceEvent> {
        panic!("unexpected follow")
    }
    fn append_stage_piece_on(
        &mut self,
        id: CommandKey,
        _: &CommandPiece,
        _: Option<&WorkspaceTicketBytes>,
    ) -> CommandAnswer {
        assert!(self.0.replace(id).is_none());
        CommandAnswer::Later
    }
}

#[test]
fn cancelled_appends_release_both_tables_on_one_open_link() {
    let (mut gateway, _outputs) = GatewayLink::new(
        Arc::new(ManualLinkClock::at_unix_ms(0)),
        NegativeControls::none(),
    );
    let mut daemon = DaemonLink::new(NegativeControls::none());
    let mut source = DelayedAppend::default();
    let mut local = Endpoint::default();
    let mut remote = Endpoint {
        server: true,
        ..Default::default()
    };
    let connection = gateway.dial().unwrap();
    gateway.established(connection, &mut local);
    gateway.turn(connection, &mut local, false);
    local.transfer(&mut remote);
    daemon.read(&mut remote, &mut source);
    daemon.turn(&mut remote, &mut source, vec![]);
    remote.transfer(&mut local);
    gateway.read(connection, &mut local, true);
    let control = daemon.streams.keys().copied().collect::<Vec<_>>();
    assert_eq!(control.len(), 1);
    for index in 1..=257 {
        let request = RequestId(index);
        let piece = CommandPiece {
            request_id: request,
            session: SessionRef {
                session_id: "session-a".into(),
                history: 1,
            },
            stage_id: "stage-a".into(),
            stage_seq: 0,
            payload: StagePieceBytes::new(vec![1]).unwrap(),
        };
        gateway.push_command(GatewayCommand::SendCommandPiece { connection, piece });
        gateway.turn(connection, &mut local, false);
        local.transfer(&mut remote);
        daemon.read(&mut remote, &mut source);
        let command = source.0.take().expect("the slot must be reusable");
        assert_eq!(command.request, request);
        assert_eq!(daemon.awaiting_command.len(), 1);
        assert_eq!(daemon.offers.command_lanes(), 1);
        if index == 257 {
            daemon.connection_closed(&mut source);
            assert!(daemon.awaiting_command.is_empty());
            assert!(daemon.streams.is_empty());
            assert_eq!(daemon.offers.command_lanes(), 0);
            return;
        }
        let cancelled = index % 2 == 0;
        if cancelled {
            gateway.push_command(GatewayCommand::RetireCommandCall {
                connection,
                request,
            });
            gateway.turn(connection, &mut local, false);
            local.transfer(&mut remote);
            daemon.turn(&mut remote, &mut source, vec![]);
            assert!(daemon.awaiting_command.is_empty());
        }
        // The local cancellation answer may also arrive after STOP_SENDING.
        daemon.turn(
            &mut remote,
            &mut source,
            vec![DaemonCommand::AnswerCommand {
                command,
                outcome: CommandWireOutcome::Unavailable,
            }],
        );
        assert!(daemon.awaiting_command.is_empty());
        assert_eq!(daemon.streams.keys().copied().collect::<Vec<_>>(), control);
        assert_eq!(daemon.offers.command_lanes(), 0);
        assert_eq!(daemon.stats().command_replies_written, index.div_ceil(2));
        remote.transfer(&mut local);
        gateway.read(connection, &mut local, true);
    }
}
