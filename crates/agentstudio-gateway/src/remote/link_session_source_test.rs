//! The link source against a scripted link: what it asks of the link is read from the
//! commands it sends, and the link's answers are outputs the test hands it, in order.

use agentstudio_gateway_contract::session_contract::EndpointRef;
use agentstudio_link_wire::{ConnectionNumber, FollowEnd, RouterFrame};

use super::*;
use crate::remote::link_page_calls::tests::{carried, fixture, target};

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

fn link_session() -> LinkSessionRef {
    LinkSessionRef {
        session_id: "native/thread".to_owned(),
        history: 2,
    }
}

struct ScriptedLink {
    source: Arc<LinkSessionSource>,
    commands: mpsc::UnboundedReceiver<GatewayCommand>,
    outputs: mpsc::UnboundedSender<GatewayOutput>,
}

impl ScriptedLink {
    fn new() -> Self {
        let (sent, commands) = mpsc::unbounded_channel();
        let (outputs, handed_on) = mpsc::unbounded_channel();
        let handed_on = stream::unfold(handed_on, |mut handed_on| async move {
            handed_on.recv().await.map(|output| (output, handed_on))
        });
        let source = LinkSessionSource::new(
            Arc::new(move |command| {
                let _ = sent.send(command);
            }),
            handed_on,
            Arc::new(FixedLinkSessions::new([(target(), link_session())])),
        );
        Self {
            source: Arc::new(source),
            commands,
            outputs,
        }
    }

    async fn next_command(&mut self) -> GatewayCommand {
        self.commands.recv().await.unwrap()
    }

    async fn page_asked(&mut self) -> PageRequest {
        match self.next_command().await {
            GatewayCommand::RequestPage(request) => request,
            other => panic!("a page ask, got {other:?}"),
        }
    }

    fn hand_on(&self, output: GatewayOutput) {
        self.outputs.send(output).unwrap();
    }

    fn sent_since(&mut self) -> Vec<GatewayCommand> {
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

fn cancels(commands: &[GatewayCommand], request: RequestId) -> bool {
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
    assert_eq!(kinds, ["history", "cut", "live", "piece", "startAgain"]);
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

#[tokio::test]
async fn search_and_inspect_are_not_carried_over_the_link() {
    // Arrange
    let mut link = ScriptedLink::new();
    let search = SourceSearchRequest {
        endpoint: target().endpoint,
        words: "message 7".to_owned().try_into().unwrap(),
        limit: 10,
    };

    // Act
    let searched = link.source.search(search, CancellationToken::new()).await;
    let inspected = link
        .source
        .inspect(InspectArguments { target: target() })
        .await;

    // Assert: both answer `Unavailable` and nothing is asked of the link.
    assert!(matches!(
        searched,
        Err(SourceReadError::Source(SessionSourceError::Unavailable))
    ));
    assert!(matches!(inspected, Err(SessionSourceError::Unavailable)));
    assert!(link.sent_since().is_empty());
}
