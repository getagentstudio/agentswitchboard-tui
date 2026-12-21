//! A lost link through the link source, against a scripted link: reads, inspects and searches
//! waiting on it fail as unavailable, and so does every later one, at once and with nothing
//! asked of the link, until a newer connection admits reads again.
//!
//! "At once" is checked by polling the call a single time (`now_or_never`): a call that would
//! wait for the link is still pending there, so a hang fails the case without a timer.

use agentstudio_gateway_contract::session_contract::EndpointRef;
use agentstudio_link_wire::ConnectionNumber;
use futures_util::FutureExt;

use super::tests::{ScriptedLink, link_session};
use super::*;
use crate::remote::link_page_calls::tests::{carried, fixture, target};
use crate::remote::link_session_addresses::FixedLinkSessions;
use tokio::sync::mpsc;

fn newest() -> SourcePageRequest {
    SourcePageRequest {
        target: target(),
        selector: SourcePageSelector::Newest,
        item_limit: 20,
        max_bytes: 400 * 1024,
    }
}

fn search_request(endpoint: EndpointRef) -> SourceSearchRequest {
    SourceSearchRequest {
        endpoint,
        words: "message 7".to_owned().try_into().unwrap(),
        limit: 10,
    }
}

fn unavailable_read<T: std::fmt::Debug>(outcome: Result<T, SourceReadError>) -> bool {
    matches!(
        outcome,
        Err(SourceReadError::Source(SessionSourceError::Unavailable))
    )
}

/// A read, an inspect and a search, each polled once: `None` for one still waiting.
struct AnsweredOnFirstPoll {
    read: Option<Result<SourcePageOutcome, SourceReadError>>,
    inspect: Option<Result<InspectResult, SessionSourceError>>,
    search: Option<Result<SourceSearchResult, SourceReadError>>,
}

fn ask_each_once(
    source: &LinkSessionSource<crate::ports::task_spawner::tests::TestSpawner>,
) -> AnsweredOnFirstPoll {
    AnsweredOnFirstPoll {
        read: source
            .read_page(newest(), CancellationToken::new())
            .now_or_never(),
        inspect: source
            .inspect(InspectArguments { target: target() })
            .now_or_never(),
        search: source
            .search(search_request(target().endpoint), CancellationToken::new())
            .now_or_never(),
    }
}

fn page_asks(commands: &[GatewayCommand]) -> usize {
    commands
        .iter()
        .filter(|command| matches!(command, GatewayCommand::RequestPage(_)))
        .count()
}

/// Lets the task reading the link's outputs take everything handed on so far.
async fn outputs_taken() {
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
}

/// A read, an inspect and a search waiting on the link, then the connection lost. Returns
/// how each waiting one ended.
async fn lost_while_waiting(link: &mut ScriptedLink) -> [bool; 3] {
    let source = link.source.clone();
    let reading =
        tokio::spawn(async move { source.read_page(newest(), CancellationToken::new()).await });
    link.page_asked().await;
    let source = link.source.clone();
    let inspecting =
        tokio::spawn(async move { source.inspect(InspectArguments { target: target() }).await });
    link.page_asked().await;
    let source = link.source.clone();
    let searching = tokio::spawn(async move {
        source
            .search(search_request(target().endpoint), CancellationToken::new())
            .await
    });
    link.page_asked().await;
    link.hand_on(GatewayOutput::ConnectionLost {
        connection: ConnectionNumber(1),
    });
    [
        unavailable_read(reading.await.unwrap()),
        matches!(
            inspecting.await.unwrap(),
            Err(SessionSourceError::Unavailable)
        ),
        unavailable_read(searching.await.unwrap()),
    ]
}

#[tokio::test]
async fn a_lost_connection_fails_waiting_and_later_reads_inspects_and_searches_at_once() {
    // Arrange
    let mut link = ScriptedLink::new();

    // Act: the loss ends the three waiting; then three more are made.
    let waiting = lost_while_waiting(&mut link).await;
    let _cancels_of_the_waiting = link.sent_since();
    let AnsweredOnFirstPoll {
        read,
        inspect,
        search,
    } = ask_each_once(&link.source);

    // Assert
    assert_eq!(waiting, [true, true, true]);
    assert!(read.is_some_and(unavailable_read), "a later read waited");
    assert!(
        matches!(inspect, Some(Err(SessionSourceError::Unavailable))),
        "a later inspect waited"
    );
    assert!(
        search.is_some_and(unavailable_read),
        "a later search waited"
    );
    assert_eq!(page_asks(&link.sent_since()), 0, "nothing was asked");
}

#[tokio::test]
async fn only_a_newer_connections_accepted_ticket_puts_asks_on_the_link_again() {
    // Arrange: connection 1 lost.
    let mut link = ScriptedLink::new();
    lost_while_waiting(&mut link).await;
    let _cancels_of_the_waiting = link.sent_since();

    // Act: a late acceptance naming the lost connection, then connection 2's.
    link.hand_on(GatewayOutput::WorkspaceTicketAccepted {
        connection: ConnectionNumber(1),
        grant_generation: 1,
    });
    outputs_taken().await;
    let on_the_lost_one = link
        .source
        .read_page(newest(), CancellationToken::new())
        .now_or_never();
    let asked_on_the_lost_one = page_asks(&link.sent_since());
    link.hand_on(GatewayOutput::WorkspaceTicketAccepted {
        connection: ConnectionNumber(2),
        grant_generation: 2,
    });
    outputs_taken().await;
    let on_the_newer_one = link
        .source
        .read_page(newest(), CancellationToken::new())
        .now_or_never();
    let asked_on_the_newer_one = page_asks(&link.sent_since());

    // Assert: refused at once on the lost connection; waits for its answer on the newer one.
    assert!(on_the_lost_one.is_some_and(unavailable_read));
    assert_eq!(asked_on_the_lost_one, 0);
    assert!(on_the_newer_one.is_none(), "{on_the_newer_one:?}");
    assert_eq!(asked_on_the_newer_one, 1);
}

#[tokio::test]
async fn once_the_links_outputs_end_every_later_ask_fails_at_once_with_nothing_asked() {
    // Arrange: a link whose outputs end before anything is asked.
    let (sent, mut commands) = mpsc::channel(64);
    let (outputs, handed_on) = mpsc::channel::<GatewayOutput>(64);
    let handed_on = stream::unfold(handed_on, |mut handed_on| async move {
        handed_on.recv().await.map(|output| (output, handed_on))
    });
    let source = LinkSessionSource::<crate::ports::task_spawner::tests::TestSpawner>::new(
        Arc::new(move |command| {
            let _ = sent.try_send(command);
        }),
        handed_on,
        Arc::new(FixedLinkSessions::new([(target(), link_session())])),
    );

    // Act
    drop(outputs);
    outputs_taken().await;
    let AnsweredOnFirstPoll {
        read,
        inspect,
        search,
    } = ask_each_once(&source);

    // Assert
    assert!(read.is_some_and(unavailable_read), "a read waited");
    assert!(
        matches!(inspect, Some(Err(SessionSourceError::Unavailable))),
        "an inspect waited"
    );
    assert!(search.is_some_and(unavailable_read), "a search waited");
    let sent_commands: Vec<GatewayCommand> =
        std::iter::from_fn(|| commands.try_recv().ok()).collect();
    assert_eq!(page_asks(&sent_commands), 0);
}

fn watch_target() -> ObserveArguments {
    ObserveArguments {
        target: target(),
        timeout_seconds: 30,
        max_events: 50,
        max_bytes: 1024 * 1024,
        after_sequence: None,
        epoch: None,
    }
}

fn opens_follow(commands: &[GatewayCommand]) -> bool {
    commands
        .iter()
        .any(|command| matches!(command, GatewayCommand::OpenFollow { .. }))
}

#[tokio::test]
async fn a_loss_right_after_the_newest_page_ends_the_observation_unavailable_with_no_follow() {
    // Arrange: an observation waiting on its newest page.
    let mut link = ScriptedLink::new();
    let source = link.source.clone();
    let observing = tokio::spawn(async move {
        source
            .observe(watch_target(), CancellationToken::new())
            .await
    });
    let asked = link.page_asked().await;

    // Act: the page is answered and the connection lost, both before the observation
    // takes its page and opens the follow.
    link.hand_on(GatewayOutput::PagePublished {
        request: asked.request_id,
        connection: ConnectionNumber(1),
        page: carried(&fixture("newest-page")),
    });
    link.hand_on(GatewayOutput::ConnectionLost {
        connection: ConnectionNumber(1),
    });
    let observed = observing.await.unwrap();

    // Assert
    assert!(
        matches!(observed, Err(SessionSourceError::Unavailable)),
        "the observation went on after the loss"
    );
    assert!(lock(&link.source.routes).follow.is_none());
    assert!(!opens_follow(&link.sent_since()));
}

#[tokio::test]
async fn outputs_ending_right_after_the_newest_page_end_the_observation_unavailable() {
    // Arrange: a link whose outputs the test can end, and an observation waiting on its
    // newest page.
    let (sent, mut commands) = mpsc::channel(64);
    let (outputs, handed_on) = mpsc::channel::<GatewayOutput>(64);
    let handed_on = stream::unfold(handed_on, |mut handed_on| async move {
        handed_on.recv().await.map(|output| (output, handed_on))
    });
    let source = Arc::new(LinkSessionSource::<
        crate::ports::task_spawner::tests::TestSpawner,
    >::new(
        Arc::new(move |command| {
            let _ = sent.try_send(command);
        }),
        handed_on,
        Arc::new(FixedLinkSessions::new([(target(), link_session())])),
    ));
    let observer = source.clone();
    let observing = tokio::spawn(async move {
        observer
            .observe(watch_target(), CancellationToken::new())
            .await
    });
    let Some(GatewayCommand::RequestPage(asked)) = commands.recv().await else {
        panic!("the newest page ask");
    };

    // Act: the page is answered, then the link's outputs end.
    outputs
        .try_send(GatewayOutput::PagePublished {
            request: asked.request_id,
            connection: ConnectionNumber(1),
            page: carried(&fixture("newest-page")),
        })
        .unwrap();
    drop(outputs);
    let observed = observing.await.unwrap();

    // Assert
    assert!(
        matches!(observed, Err(SessionSourceError::Unavailable)),
        "the observation went on after the link was gone"
    );
    assert!(lock(&source.routes).follow.is_none());
    let sent_commands: Vec<GatewayCommand> =
        std::iter::from_fn(|| commands.try_recv().ok()).collect();
    assert!(!opens_follow(&sent_commands));
}
