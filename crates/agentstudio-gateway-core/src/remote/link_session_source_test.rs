//! The link source against a scripted link: what it asks of the link is read from the
//! commands it sends, and the link's answers are outputs the test hands it, in order.

use agentstudio_gateway_contract::session_contract::EndpointRef;
use agentstudio_link_wire::{ConnectionNumber, FollowEnd, RouterFrame};

use super::*;
use crate::remote::link_page_calls::tests::{carried, fixture, target};
use crate::remote::link_session_addresses::FixedLinkSessions;
use agentstudio_link_core::FollowEffect;
use agentstudio_link_wire::FollowStart;
use tokio::sync::mpsc;

const FOLLOW_FIXTURES: &str = include_str!(
    "../../../agentstudio-gateway-contract/contract/router-read-contract/FollowFrame.fixtures.json"
);

fn follow_fixture(name: &str) -> RouterFrame {
    let examples: serde_json::Value = serde_json::from_str(FOLLOW_FIXTURES).unwrap();
    let example = examples["examples"]
        .as_array()
        .unwrap()
        .iter()
        .find(|example| example["name"] == name)
        .unwrap();
    RouterFrame::new(serde_json::to_vec(&example["value"]).unwrap()).unwrap()
}

pub(super) fn link_session() -> LinkSessionRef {
    LinkSessionRef {
        session_id: "native/thread".to_owned(),
        history: 2,
    }
}

pub(super) struct ScriptedLink {
    pub(super) source: Arc<LinkSessionSource<crate::ports::task_spawner::tests::TestSpawner>>,
    commands: mpsc::Receiver<GatewayCommand>,
    outputs: mpsc::Sender<GatewayOutput>,
}

impl ScriptedLink {
    pub(super) fn new() -> Self {
        Self::with_limits(FollowQueueLimits::default())
    }

    fn with_limits(limits: FollowQueueLimits) -> Self {
        Self::with_target(limits, target())
    }

    pub(super) fn with_target(limits: FollowQueueLimits, session: SessionRef) -> Self {
        let (sent, commands) = mpsc::channel(64);
        let (outputs, handed_on) = mpsc::channel(64);
        let handed_on = stream::unfold(handed_on, |mut handed_on| async move {
            handed_on.recv().await.map(|output| (output, handed_on))
        });
        let source = LinkSessionSource::<crate::ports::task_spawner::tests::TestSpawner>::new(
            Arc::new(move |command| {
                let _ = sent.try_send(command);
            }),
            handed_on,
            Arc::new(FixedLinkSessions::new([(session, link_session())])),
        );
        Self {
            source: Arc::new(source.with_follow_queue_limits(limits)),
            commands,
            outputs,
        }
    }

    pub(super) async fn next_command(&mut self) -> GatewayCommand {
        self.commands.recv().await.unwrap()
    }

    pub(super) async fn page_asked(&mut self) -> PageRequest {
        match self.next_command().await {
            GatewayCommand::RequestPage(request) => request,
            other => panic!("a page ask, got {other:?}"),
        }
    }

    pub(super) fn hand_on(&self, output: GatewayOutput) {
        self.outputs.try_send(output).unwrap();
    }

    pub(super) fn sent_since(&mut self) -> Vec<GatewayCommand> {
        std::iter::from_fn(|| self.commands.try_recv().ok()).collect()
    }
}

fn newest(item_limit: u32) -> SourcePageRequest {
    SourcePageRequest {
        target: target(),
        selector: SourcePageSelector::Newest,
        item_limit,
        max_bytes: 400 * 1024,
    }
}

fn observe_arguments() -> ObserveArguments {
    ObserveArguments {
        target: target(),
        timeout_seconds: 30,
        max_events: 50,
        max_bytes: 1024 * 1024,
        after_sequence: None,
        epoch: None,
    }
}

pub(super) fn cancels(commands: &[GatewayCommand], request: RequestId) -> bool {
    commands
        .iter()
        .any(|command| matches!(command, GatewayCommand::CancelPage(id) if *id == request))
}

#[tokio::test]
async fn a_page_read_is_one_router_call_and_returns_the_routers_page() {
    // Arrange
    let mut link = ScriptedLink::new();
    let source = link.source.clone();
    let reading =
        tokio::spawn(async move { source.read_page(newest(20), CancellationToken::new()).await });

    // Act
    let asked = link.page_asked().await;
    link.hand_on(GatewayOutput::PagePublished {
        request: asked.request_id,
        connection: ConnectionNumber(1),
        page: carried(&fixture("newest-page")),
    });
    let outcome = reading.await.unwrap().unwrap();

    // Assert
    assert_eq!(asked.session, link_session());
    assert!(matches!(asked.query, PageQuery::RouterCall { .. }));
    let SourcePageOutcome::Page(page) = outcome else {
        panic!("a page, got {outcome:?}");
    };
    assert_eq!(page.items.len(), 1);
    assert!(link.sent_since().is_empty(), "nothing more was asked");
}

#[tokio::test]
async fn a_cancelled_page_read_cancels_its_page_on_the_link() {
    // Arrange
    let mut link = ScriptedLink::new();
    let source = link.source.clone();
    let cancellation = CancellationToken::new();
    let token = cancellation.clone();
    let reading = tokio::spawn(async move { source.read_page(newest(20), token).await });
    let asked = link.page_asked().await;

    // Act
    cancellation.cancel();
    let outcome = reading.await.unwrap();

    // Assert
    assert!(matches!(outcome, Err(SourceReadError::Cancelled)));
    assert!(cancels(&link.sent_since(), asked.request_id));
}

#[tokio::test]
async fn a_page_read_its_caller_lets_go_of_cancels_its_page_on_the_link() {
    // Arrange
    let mut link = ScriptedLink::new();
    let source = link.source.clone();
    let reading =
        tokio::spawn(async move { source.read_page(newest(20), CancellationToken::new()).await });
    let asked = link.page_asked().await;

    // Act
    reading.abort();
    let _ = reading.await;

    // Assert
    assert!(cancels(&link.sent_since(), asked.request_id));
}

#[tokio::test]
async fn a_lost_connection_ends_waiting_reads_and_lets_go_of_their_pages() {
    // Arrange
    let mut link = ScriptedLink::new();
    let source = link.source.clone();
    let reading =
        tokio::spawn(async move { source.read_page(newest(20), CancellationToken::new()).await });
    let asked = link.page_asked().await;

    // Act
    link.hand_on(GatewayOutput::ConnectionLost {
        connection: ConnectionNumber(1),
    });
    let outcome = reading.await.unwrap();

    // Assert
    assert!(matches!(
        outcome,
        Err(SourceReadError::Source(SessionSourceError::Unavailable))
    ));
    assert!(matches!(
        link.next_command().await,
        GatewayCommand::CancelPage(id) if id == asked.request_id
    ));
}

#[tokio::test]
async fn a_target_this_gateway_may_not_read_is_denied_with_nothing_asked() {
    let mut link = ScriptedLink::new();
    let mut elsewhere = newest(20);
    elsewhere.target.endpoint = EndpointRef {
        service_id: "00000000-0000-4000-8000-000000000009".to_owned(),
        endpoint_id: "00000000-0000-4000-8000-000000000009".to_owned(),
    };

    let outcome = link
        .source
        .read_page(elsewhere, CancellationToken::new())
        .await;

    assert!(matches!(
        outcome,
        Err(SourceReadError::Source(SessionSourceError::Denied))
    ));
    assert!(link.sent_since().is_empty());
}

/// Starts an observation and answers its newest page; returns the stream once the follow
/// is asked for, with the cut it was asked after.
async fn observing(link: &mut ScriptedLink) -> (ObservationStream, EventNumber) {
    observing_until(link, CancellationToken::new()).await
}

/// As `observing`, with the observation cancelled by `cancellation`.
async fn observing_until(
    link: &mut ScriptedLink,
    cancellation: CancellationToken,
) -> (ObservationStream, EventNumber) {
    let source = link.source.clone();
    let opening =
        tokio::spawn(async move { source.observe(observe_arguments(), cancellation).await });
    let asked = link.page_asked().await;
    link.hand_on(GatewayOutput::PagePublished {
        request: asked.request_id,
        connection: ConnectionNumber(1),
        page: carried(&fixture("newest-page")),
    });
    let observation = opening.await.unwrap().unwrap();
    let GatewayCommand::OpenFollow {
        session,
        after,
        focus,
    } = link.next_command().await
    else {
        panic!("the follow after the newest page");
    };
    assert_eq!((session, focus.session), (link_session(), link_session()));
    (observation, after)
}

fn opened(after: EventNumber) -> GatewayOutput {
    GatewayOutput::Follow(FollowEffect::OpenAttempt(FollowStart::After {
        position: after,
    }))
}

#[tokio::test]
async fn an_observation_is_the_newest_page_then_the_follow_after_its_cut() {
    // Arrange
    let mut link = ScriptedLink::new();
    let (observation, after) = observing(&mut link).await;

    // Act: an output from the follow this one replaced, then this follow's own.
    link.hand_on(GatewayOutput::LiveEvent {
        event: EventNumber(40),
        frame: follow_fixture("saved-event"),
    });
    link.hand_on(opened(after));
    link.hand_on(GatewayOutput::LiveEvent {
        event: EventNumber(42),
        frame: follow_fixture("saved-event"),
    });
    link.hand_on(GatewayOutput::LivePiece {
        frame: follow_fixture("text-addition"),
    });
    link.hand_on(GatewayOutput::FollowEnded(FollowEnd::StartAgain));
    let seen: Vec<SessionObservation> = observation.collect().await;

    // Assert
    assert_eq!(
        after,
        EventNumber(41),
        "the follow starts after the page's cut"
    );
    let kinds: Vec<&str> = seen
        .iter()
        .map(|observation| match observation {
            SessionObservation::History { .. } => "history",
            SessionObservation::SnapshotEnd(_) => "cut",
            SessionObservation::Live { .. } => "live",
            SessionObservation::LivePiece { .. } => "piece",
            SessionObservation::Ended(EndReason::StartAgain) => "startAgain",
            _ => "other",
        })
        .collect();
    assert_eq!(
        kinds,
        ["history", "history", "cut", "live", "piece", "startAgain"]
    );
}

#[tokio::test]
async fn each_follow_ending_ends_the_observation_with_its_own_reason() {
    let endings = [
        (
            GatewayOutput::FollowEnded(FollowEnd::Continue),
            EndReason::Continue,
        ),
        (GatewayOutput::FollowEnded(FollowEnd::Stop), EndReason::Stop),
        (
            GatewayOutput::FollowEnded(FollowEnd::NotAdmitted),
            EndReason::NotAdmitted,
        ),
        (
            GatewayOutput::ConnectionLost {
                connection: ConnectionNumber(1),
            },
            EndReason::Lost,
        ),
    ];

    for (output, reason) in endings {
        // Arrange
        let mut link = ScriptedLink::new();
        let (observation, after) = observing(&mut link).await;

        // Act
        link.hand_on(opened(after));
        link.hand_on(output);
        let seen: Vec<SessionObservation> = observation.collect().await;

        // Assert
        let last = seen.last().unwrap();
        assert!(
            matches!(last, SessionObservation::Ended(ended) if *ended == reason),
            "expected {reason:?}, got {last:?}"
        );
    }
}

#[tokio::test]
async fn a_lost_link_ends_even_a_follow_that_has_not_opened_yet() {
    let mut link = ScriptedLink::new();
    let (observation, _) = observing(&mut link).await;

    link.hand_on(GatewayOutput::ConnectionLost {
        connection: ConnectionNumber(1),
    });
    let seen: Vec<SessionObservation> = observation.collect().await;

    assert!(matches!(
        seen.last(),
        Some(SessionObservation::Ended(EndReason::Lost))
    ));
}

#[tokio::test]
async fn a_newer_observation_closes_the_one_it_replaced() {
    // Arrange
    let mut link = ScriptedLink::new();
    let (first, _) = observing(&mut link).await;

    // Act
    let (second, after) = observing(&mut link).await;
    link.hand_on(opened(after));
    link.hand_on(GatewayOutput::FollowEnded(FollowEnd::Stop));
    let first: Vec<SessionObservation> = first.collect().await;
    let second: Vec<SessionObservation> = second.collect().await;

    // Assert
    assert!(matches!(
        first.last(),
        Some(SessionObservation::Ended(EndReason::Closed))
    ));
    assert!(matches!(
        second.last(),
        Some(SessionObservation::Ended(EndReason::Stop))
    ));
}

fn closes_follow(commands: &[GatewayCommand]) -> usize {
    commands
        .iter()
        .filter(|command| matches!(command, GatewayCommand::CloseFollow))
        .count()
}

#[tokio::test]
async fn dropping_an_observation_closes_its_follow_on_the_link() {
    // Arrange
    let mut link = ScriptedLink::new();
    let (observation, after) = observing(&mut link).await;
    link.hand_on(opened(after));

    // Act
    drop(observation);

    // Assert
    assert_eq!(closes_follow(&link.sent_since()), 1);
}

#[tokio::test]
async fn cancelling_an_observation_ends_it_cancelled_and_closes_its_follow_on_the_link() {
    // Arrange
    let mut link = ScriptedLink::new();
    let cancellation = CancellationToken::new();
    let (observation, after) = observing_until(&mut link, cancellation.clone()).await;
    link.hand_on(opened(after));

    // Act
    cancellation.cancel();
    let seen: Vec<SessionObservation> = observation.collect().await;

    // Assert
    assert!(matches!(
        seen.last(),
        Some(SessionObservation::Ended(EndReason::Cancelled))
    ));
    assert_eq!(closes_follow(&link.sent_since()), 1);
}

#[tokio::test]
async fn dropping_a_replaced_observation_leaves_the_newer_follow_open() {
    // Arrange
    let mut link = ScriptedLink::new();
    let (first, _) = observing(&mut link).await;
    let (second, after) = observing(&mut link).await;
    link.hand_on(opened(after));

    // Act
    drop(first);
    let after_first = link.sent_since();
    drop(second);
    let after_second = link.sent_since();

    // Assert
    assert_eq!(
        closes_follow(&after_first),
        0,
        "the replaced one closes nothing"
    );
    assert_eq!(closes_follow(&after_second), 1);
}

fn live_piece() -> GatewayOutput {
    GatewayOutput::LivePiece {
        frame: follow_fixture("text-addition"),
    }
}

async fn stalled_follow(limits: FollowQueueLimits) {
    use crate::manual_clock_test::ManualLinkClock;
    use agentstudio_gateway_contract::session_command_wire::SessionCommandOutcome;
    use agentstudio_link_wire::{CommandReply, CommandWireOutcome, RouterReply};
    use serde_json::json;

    let mut link = ScriptedLink::with_limits(limits);
    let source = Arc::into_inner(link.source).unwrap();
    link.source = Arc::new(source.with_command_driving(
        Arc::new(ManualLinkClock::at_unix_ms(1_700_000_000_000)),
        Some(ConnectionNumber(1)),
    ));
    let (mut stream, after) = observing(&mut link).await;
    let cut = loop {
        if let SessionObservation::SnapshotEnd(cursor) = stream.next().await.unwrap() {
            break cursor;
        }
    };
    let source = link.source.clone();
    let read =
        tokio::spawn(async move { source.read_page(newest(20), CancellationToken::new()).await });
    let page = link.page_asked().await;
    let source = link.source.clone();
    let driving = tokio::spawn(async move {
        source
            .drive(DrivingCall::Interrupt {
                target: target(),
                request: json!({"requestId": "01936b2e-1a2b-7c3d-8e4f-000000000002",
                "action":{"kind":"interruptTurn","targetTurnId":"turn-1"}})
                .as_object()
                .unwrap()
                .clone(),
            })
            .await
    });
    let GatewayCommand::SendCommandCall { connection, call } = link.next_command().await else {
        panic!("expected a command");
    };
    link.hand_on(opened(after));
    link.hand_on(live_piece());
    link.hand_on(live_piece());
    link.hand_on(GatewayOutput::PagePublished {
        request: page.request_id,
        connection,
        page: carried(&fixture("newest-page")),
    });
    let reply = json!({"kind":"answered","ending":{"kind":"stopRequested","eventNumber":43,"turnId":"turn-1"}});
    link.hand_on(GatewayOutput::CommandReply {
        connection,
        reply: CommandReply {
            request_id: call.request_id,
            outcome: CommandWireOutcome::Answered(
                RouterReply::new(serde_json::to_vec(&reply).unwrap()).unwrap(),
            ),
        },
    });
    assert!(matches!(
        read.await.unwrap().unwrap(),
        SourcePageOutcome::Page(_)
    ));
    assert_eq!(
        driving.await.unwrap().unwrap().outcome,
        SessionCommandOutcome::OnRecord { receipt: 43 }
    );
    assert_eq!(closes_follow(&link.sent_since()), 1);
    assert!(
        matches!(stream.next().await, Some(SessionObservation::Gap {cursor, reason:GapReason::Lag}) if cursor == cut)
    );
    assert!(stream.next().await.is_none());
    assert!(link.sent_since().is_empty());
}

#[tokio::test]
async fn item_overflow_closes_only_the_follow() {
    stalled_follow(FollowQueueLimits {
        max_items: 1,
        ..Default::default()
    })
    .await;
}

#[tokio::test]
async fn byte_overflow_closes_only_the_follow() {
    stalled_follow(FollowQueueLimits {
        max_bytes: size_of::<GatewayOutput>() + follow_fixture("text-addition").len(),
        ..Default::default()
    })
    .await;
}

#[tokio::test]
async fn a_full_follow_reports_loss_or_replacement_before_backlog() {
    for lost in [false, true] {
        let mut link = ScriptedLink::with_limits(FollowQueueLimits {
            max_items: 1,
            ..Default::default()
        });
        let (mut stream, after) = observing(&mut link).await;
        while !matches!(
            stream.next().await.unwrap(),
            SessionObservation::SnapshotEnd(_)
        ) {}
        link.hand_on(opened(after));
        link.hand_on(live_piece());
        let expected = if lost {
            let source = link.source.clone();
            let reading = tokio::spawn(async move {
                source.read_page(newest(20), CancellationToken::new()).await
            });
            let asked = link.page_asked().await;
            link.hand_on(GatewayOutput::ConnectionLost {
                connection: ConnectionNumber(1),
            });
            assert!(
                matches!(link.next_command().await, GatewayCommand::CancelPage(id) if id == asked.request_id)
            );
            assert!(matches!(
                reading.await.unwrap(),
                Err(SourceReadError::Source(SessionSourceError::Unavailable))
            ));
            EndReason::Lost
        } else {
            drop(observing(&mut link).await);
            EndReason::Closed
        };
        assert!(
            matches!(stream.next().await,Some(SessionObservation::Ended(reason)) if reason == expected)
        );
        assert!(stream.next().await.is_none());
    }
}
