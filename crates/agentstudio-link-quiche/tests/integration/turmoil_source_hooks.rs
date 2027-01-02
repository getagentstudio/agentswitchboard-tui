#![expect(clippy::disallowed_methods, reason = "T-0368")]
//! The daemon's source hooks for a source that answers later (the Router
//! bridge, M10), on the real gateway and daemon links over the simulated
//! network: an answer written once on the stream still waiting for it, never
//! on another connection's, and every read and follow the link stops reaching
//! the source as a cancel naming its connection (R6, R9).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use agentstudio_link_quiche::{
    DaemonCommand, FollowKey, GatewayCommand, GatewayHandle, GatewayOutput, LinkSerial,
    NegativeControls, ReadKey, ScriptedSource, SourceEvent, SourcePage, TokioLinkClock,
    UNREAD_UNIX_ORIGIN_MS,
};
use agentstudio_link_wire::{
    EventNumber, PageEnd, PageRequest, RequestId, SessionRef, WorkspaceTicketBytes,
};

use crate::turmoil_harness::{
    TURN, dial, hello, next, page, page_frame, screen, session, simulation, start_daemon_with,
};

/// A source whose every read is answered later, recording what the link
/// asked of it and what it cancelled.
#[derive(Default)]
struct AnsweringLater {
    reads: Vec<ReadKey>,
    cancelled_reads: Vec<ReadKey>,
    follows: Vec<FollowKey>,
    cancelled_follows: Vec<FollowKey>,
}

impl ScriptedSource for AnsweringLater {
    fn read_page(&mut self, _request: &PageRequest) -> SourcePage {
        SourcePage::answered_later()
    }

    fn cancel_read(&mut self, _request: RequestId) {}

    fn follow_from(&mut self, _session: &SessionRef, _after: EventNumber) -> Vec<SourceEvent> {
        Vec::new()
    }

    fn read_page_on(
        &mut self,
        read: ReadKey,
        _request: &PageRequest,
        _ticket: Option<&WorkspaceTicketBytes>,
    ) -> SourcePage {
        self.reads.push(read);
        SourcePage::answered_later()
    }

    fn cancel_read_on(&mut self, read: ReadKey) {
        self.cancelled_reads.push(read);
    }

    fn follow_from_on(
        &mut self,
        follow: &FollowKey,
        _after: EventNumber,
        _ticket: Option<&WorkspaceTicketBytes>,
    ) -> Vec<SourceEvent> {
        self.follows.push(follow.clone());
        Vec::new()
    }

    fn cancel_follow_on(&mut self, follow: &FollowKey) {
        self.cancelled_follows.push(follow.clone());
    }
}

fn gateway() -> (GatewayHandle, agentstudio_link_quiche::GatewayOutputs) {
    GatewayHandle::new(
        Arc::new(TokioLinkClock::starting_now(UNREAD_UNIX_ORIGIN_MS)),
        NegativeControls::none(),
    )
}

async fn wait_until(source: &Arc<Mutex<AnsweringLater>>, done: impl Fn(&AnsweringLater) -> bool) {
    while !done(&source.lock().unwrap()) {
        tokio::time::sleep(TURN).await;
    }
}

fn answer(read: ReadKey, request: u64) -> DaemonCommand {
    DaemonCommand::AnswerPage {
        read,
        page: SourcePage::whole(
            (0..3)
                .map(|index| page_frame(request, index, None))
                .collect(),
            50,
        ),
    }
}

#[test]
fn a_later_answer_is_published_once_and_never_on_another_connections_read() {
    let mut sim = simulation();
    let source = Arc::new(Mutex::new(AnsweringLater::default()));
    let daemon = start_daemon_with(&mut sim, source.clone());
    sim.client("gateway", async move {
        // Arrange: one page asked, its read taken and not yet answered.
        let (gateway, mut outputs) = gateway();
        dial(&gateway).await;
        hello(&mut outputs).await;
        gateway.send(GatewayCommand::RequestPage(page(1, "a")));
        wait_until(&source, |seen| !seen.reads.is_empty()).await;
        let read = source.lock().unwrap().reads[0];
        let elsewhere = ReadKey {
            link: LinkSerial(read.link.0 + 1),
            request: read.request,
        };

        // Act: an answer naming another connection, then the right one twice.
        daemon.send(answer(elsewhere, 9));
        tokio::time::sleep(Duration::from_secs(2)).await;
        let early = gateway.stats().publications.len();
        daemon.send(answer(read, 1));
        daemon.send(answer(read, 7));
        let published = next(
            &mut outputs,
            Duration::from_secs(5),
            |output| match output {
                GatewayOutput::PagePublished { request, page, .. } => {
                    Some((*request, page.clone()))
                }
                _ => None,
            },
        )
        .await;
        tokio::time::sleep(Duration::from_secs(2)).await;

        // Assert: nothing for another connection's answer; the page whole,
        // with the first answer's items, exactly once.
        assert_eq!(read.request, RequestId(1));
        assert_eq!(early, 0, "an answer for another connection writes nothing");
        let (request, page) = published.expect("the answer is published");
        assert_eq!(request, RequestId(1));
        assert_eq!(
            page.items,
            (0..3)
                .map(|index| page_frame(1, index, None))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            page.end,
            PageEnd::Whole {
                as_of: 50,
                item_count: 3
            }
        );
        assert_eq!(gateway.stats().publications.len(), 1, "published once");
        Ok(())
    });
    sim.run().unwrap();
}

#[test]
fn a_cancelled_page_tells_its_source_and_a_late_answer_takes_nothing() {
    let mut sim = simulation();
    let source = Arc::new(Mutex::new(AnsweringLater::default()));
    let daemon = start_daemon_with(&mut sim, source.clone());
    sim.client("gateway", async move {
        let (gateway, mut outputs) = gateway();
        dial(&gateway).await;
        hello(&mut outputs).await;
        gateway.send(GatewayCommand::RequestPage(page(1, "a")));
        wait_until(&source, |seen| !seen.reads.is_empty()).await;
        let read = source.lock().unwrap().reads[0];

        gateway.send(GatewayCommand::CancelPage(RequestId(1)));
        wait_until(&source, |seen| !seen.cancelled_reads.is_empty()).await;
        daemon.send(answer(read, 1));
        tokio::time::sleep(Duration::from_secs(2)).await;

        assert_eq!(source.lock().unwrap().cancelled_reads, vec![read]);
        assert!(gateway.stats().publications.is_empty(), "nothing is shown");
        Ok(())
    });
    sim.run().unwrap();
}

#[test]
fn unsaved_pieces_arrive_between_saved_events_in_order_without_moving_the_position() {
    let mut sim = simulation();
    let source = Arc::new(Mutex::new(AnsweringLater::default()));
    let daemon = start_daemon_with(&mut sim, source.clone());
    sim.client("gateway", async move {
        // Arrange: a follow after event 5.
        let (gateway, mut outputs) = gateway();
        dial(&gateway).await;
        hello(&mut outputs).await;
        gateway.send(GatewayCommand::OpenFollow {
            session: session("a"),
            after: EventNumber(5),
            focus: screen(),
        });
        wait_until(&source, |seen| !seen.follows.is_empty()).await;
        let follow = source.lock().unwrap().follows[0].clone();
        let saved = |event: u64| DaemonCommand::LiveOn {
            follow: follow.clone(),
            event: SourceEvent {
                event: EventNumber(event),
                frame: page_frame(event, 0, None),
            },
        };
        let piece = |seed: u64| DaemonCommand::PieceOn {
            follow: follow.clone(),
            frame: page_frame(seed, 1, None),
        };

        // Act: a saved event, two pieces of its open text, the next event.
        daemon.send(saved(6));
        daemon.send(piece(61));
        daemon.send(piece(62));
        daemon.send(saved(7));
        let mut seen = Vec::new();
        while seen.len() < 4 {
            let output = next(
                &mut outputs,
                Duration::from_secs(5),
                |output| match output {
                    GatewayOutput::LiveEvent { event, frame } => {
                        Some(format!("event {} {:?}", event.0, frame))
                    }
                    GatewayOutput::LivePiece { frame } => Some(format!("piece {frame:?}")),
                    _ => None,
                },
            )
            .await
            .expect("every live frame arrives");
            seen.push(output);
        }

        // Assert: the daemon's order, each once, pieces unnumbered.
        assert_eq!(
            seen,
            vec![
                format!("event 6 {:?}", page_frame(6, 0, None)),
                format!("piece {:?}", page_frame(61, 1, None)),
                format!("piece {:?}", page_frame(62, 1, None)),
                format!("event 7 {:?}", page_frame(7, 0, None)),
            ]
        );
        Ok(())
    });
    sim.run().unwrap();
}

#[test]
fn a_follow_replaced_on_the_same_session_stops_only_the_old_one_and_its_late_events_take_nothing() {
    let mut sim = simulation();
    let source = Arc::new(Mutex::new(AnsweringLater::default()));
    let daemon = start_daemon_with(&mut sim, source.clone());
    sim.client("gateway", async move {
        // Arrange: a follow of "a", then another of "a" that replaces it.
        let (gateway, mut outputs) = gateway();
        dial(&gateway).await;
        hello(&mut outputs).await;
        let follow_a = || GatewayCommand::OpenFollow {
            session: session("a"),
            after: EventNumber(5),
            focus: screen(),
        };
        gateway.send(follow_a());
        wait_until(&source, |seen| seen.follows.len() == 1).await;
        gateway.send(follow_a());
        wait_until(&source, |seen| {
            seen.follows.len() == 2 && !seen.cancelled_follows.is_empty()
        })
        .await;
        let (replaced, current) = {
            let seen = source.lock().unwrap();
            (seen.follows[0].clone(), seen.follows[1].clone())
        };
        let live = |follow: &FollowKey, seed: u64| DaemonCommand::LiveOn {
            follow: follow.clone(),
            event: SourceEvent {
                event: EventNumber(6),
                frame: page_frame(seed, 0, None),
            },
        };

        // Act: the replaced follow's source sends late, then the current one.
        daemon.send(live(&replaced, 66));
        daemon.send(DaemonCommand::EndFollowOn {
            follow: replaced.clone(),
            end: agentstudio_link_wire::FollowEnd::Stop,
        });
        daemon.send(live(&current, 6));
        let first_live = next(
            &mut outputs,
            Duration::from_secs(5),
            |output| match output {
                GatewayOutput::LiveEvent { frame, .. } => Some(frame.clone()),
                GatewayOutput::FollowEnded(end) => panic!("the current follow ended: {end:?}"),
                _ => None,
            },
        )
        .await;
        tokio::time::sleep(Duration::from_secs(2)).await;

        // Assert: two follows on two streams; only the old one was cancelled;
        // the current follow shows its own event and nothing of the old one.
        assert_eq!(replaced.session, current.session);
        assert_ne!(replaced.stream_id, current.stream_id);
        assert_eq!(source.lock().unwrap().cancelled_follows, vec![replaced]);
        assert_eq!(first_live, Some(page_frame(6, 0, None)));
        Ok(())
    });
    sim.run().unwrap();
}

#[test]
fn a_replaced_follow_and_a_closed_connection_stop_their_reads_upstream() {
    let mut sim = simulation();
    let source = Arc::new(Mutex::new(AnsweringLater::default()));
    start_daemon_with(&mut sim, source.clone());
    sim.client("gateway", async move {
        // Arrange: a follow of "a", then one of "b" that replaces it, and a
        // page read still waiting for its answer.
        let (gateway, mut outputs) = gateway();
        dial(&gateway).await;
        hello(&mut outputs).await;
        let follow = |name: &str| GatewayCommand::OpenFollow {
            session: session(name),
            after: EventNumber(5),
            focus: screen(),
        };
        gateway.send(follow("a"));
        wait_until(&source, |seen| seen.follows.len() == 1).await;
        gateway.send(follow("b"));
        wait_until(&source, |seen| seen.follows.len() == 2).await;
        gateway.send(GatewayCommand::RequestPage(page(3, "a")));
        wait_until(&source, |seen| !seen.reads.is_empty()).await;
        let replaced = source.lock().unwrap().follows[0].clone();
        let open_follow = source.lock().unwrap().follows[1].clone();
        let open_read = source.lock().unwrap().reads[0];

        // Act: the gateway gives the connection up.
        gateway.send(GatewayCommand::AbandonConnection);
        wait_until(&source, |seen| seen.cancelled_follows.len() >= 2).await;

        // Assert: the replaced follow was cancelled when it was replaced, and
        // the open follow and read when the connection closed.
        let seen = source.lock().unwrap();
        assert_eq!(replaced.session, session("a"));
        assert_eq!(seen.cancelled_follows, vec![replaced, open_follow]);
        assert_eq!(seen.cancelled_reads, vec![open_read]);
        Ok(())
    });
    sim.run().unwrap();
}
