//! The screen's switch through the link source (R10): only `switch_focus` moves the focus, a
//! late or repeated switch changes nothing, and every page ask and follow carries the switch as
//! it stands, so reading or observing another tab never takes the screen.

use agentstudio_gateway_contract::session_contract::EndpointRef;
use agentstudio_link_wire::ConnectionNumber;

use super::*;
use crate::remote::link_page_calls::tests::{carried, fixture};
use crate::remote::link_session_addresses::FixedLinkSessions;
use tokio::sync::mpsc;

fn target(session_id: &str) -> SessionRef {
    SessionRef {
        endpoint: EndpointRef {
            service_id: "01900000-0000-7000-8000-000000000070".to_owned(),
            endpoint_id: "mac-two".to_owned(),
        },
        session_id: session_id.to_owned(),
    }
}

fn on_link(session_id: &str) -> LinkSessionRef {
    LinkSessionRef {
        session_id: session_id.to_owned(),
        history: 1,
    }
}

fn focus(switch_number: u64, session_id: &str) -> ScreenFocus {
    ScreenFocus {
        switch_number: SwitchNumber(switch_number),
        session: on_link(session_id),
    }
}

/// A link source over two sessions, `s-a` and `s-b`, whose commands the test reads.
struct TwoSessionLink {
    source: Arc<LinkSessionSource<crate::ports::task_spawner::tests::TestSpawner>>,
    commands: mpsc::Receiver<GatewayCommand>,
    outputs: mpsc::Sender<GatewayOutput>,
}

impl TwoSessionLink {
    fn new() -> Self {
        let (sent, commands) = mpsc::channel(64);
        let (outputs, handed_on) = mpsc::channel(64);
        let handed_on = stream::unfold(handed_on, |mut handed_on| async move {
            handed_on.recv().await.map(|output| (output, handed_on))
        });
        let sessions = ["s-a", "s-b"].map(|name| (target(name), on_link(name)));
        let source = LinkSessionSource::<crate::ports::task_spawner::tests::TestSpawner>::new(
            Arc::new(move |command| {
                let _ = sent.try_send(command);
            }),
            handed_on,
            Arc::new(FixedLinkSessions::new(sessions)),
        );
        Self {
            source: Arc::new(source),
            commands,
            outputs,
        }
    }

    fn sent_since(&mut self) -> Vec<GatewayCommand> {
        std::iter::from_fn(|| self.commands.try_recv().ok()).collect()
    }

    async fn switch(&self, session_id: &str, switch_number: u64) -> SessionFocusResult {
        self.source
            .switch_focus(target(session_id), switch_number)
            .await
            .unwrap()
    }

    /// Reads the newest page of `session_id` and returns the focus its ask carried.
    async fn focus_a_read_carries(&mut self, session_id: &str) -> ScreenFocus {
        let source = self.source.clone();
        let read = SourcePageRequest {
            target: target(session_id),
            selector: SourcePageSelector::Newest,
            item_limit: 20,
            max_bytes: 400 * 1024,
        };
        let reading =
            tokio::spawn(async move { source.read_page(read, CancellationToken::new()).await });
        let GatewayCommand::RequestPage(asked) = self.commands.recv().await.unwrap() else {
            panic!("a page ask");
        };
        self.outputs
            .try_send(GatewayOutput::PagePublished {
                request: asked.request_id,
                connection: ConnectionNumber(1),
                page: carried(&fixture("newest-page")),
            })
            .unwrap();
        reading.await.unwrap().unwrap();
        assert_eq!(asked.session, on_link(session_id));
        asked.focus
    }
}

fn switches(commands: &[GatewayCommand]) -> Vec<ScreenFocus> {
    commands
        .iter()
        .filter_map(|command| match command {
            GatewayCommand::Switch(focus) => Some(focus.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn the_first_switch_from_a_clean_start_is_taken_and_told_to_the_link() {
    // Arrange
    let mut link = TwoSessionLink::new();

    // Act
    let first = link.switch("s-a", 1).await;
    let second = link.switch("s-b", 2).await;

    // Assert
    assert_eq!(
        (first.accepted, first.current_switch_number),
        (true, 1),
        "switch 1 is the first switch, never collides with a counter the source began"
    );
    assert_eq!((second.accepted, second.current_switch_number), (true, 2));
    assert_eq!(
        switches(&link.sent_since()),
        [focus(1, "s-a"), focus(2, "s-b")]
    );
}

#[tokio::test]
async fn a_late_or_repeated_switch_is_not_taken_and_sends_nothing() {
    // Arrange
    let mut link = TwoSessionLink::new();
    link.switch("s-b", 3).await;
    link.sent_since();

    // Act
    let late = link.switch("s-a", 2).await;
    let repeated = link.switch("s-a", 3).await;

    // Assert
    assert_eq!((late.accepted, late.current_switch_number), (false, 3));
    assert_eq!(
        (repeated.accepted, repeated.current_switch_number),
        (false, 3)
    );
    assert!(link.sent_since().is_empty(), "no switch reached the link");
    assert_eq!(link.focus_a_read_carries("s-a").await, focus(3, "s-b"));
}

#[tokio::test]
async fn reading_or_observing_another_tab_carries_the_screens_switch_and_never_takes_it() {
    // Arrange
    let mut link = TwoSessionLink::new();
    link.switch("s-a", 1).await;
    link.sent_since();

    // Act: a background read of B, then the screen's observation of B opening its follow.
    let read_focus = link.focus_a_read_carries("s-b").await;
    let source = link.source.clone();
    let watch = ObserveArguments {
        target: target("s-b"),
        timeout_seconds: 30,
        max_events: 20,
        max_bytes: 1024 * 1024,
        after_sequence: None,
        epoch: None,
    };
    let opening =
        tokio::spawn(async move { source.observe(watch, CancellationToken::new()).await });
    let GatewayCommand::RequestPage(asked) = link.commands.recv().await.unwrap() else {
        panic!("the observation's newest page");
    };
    link.outputs
        .try_send(GatewayOutput::PagePublished {
            request: asked.request_id,
            connection: ConnectionNumber(1),
            page: carried(&fixture("newest-page")),
        })
        .unwrap();
    let _observation = opening.await.unwrap().unwrap();
    let opened = link.sent_since();
    let next = link.switch("s-b", 2).await;

    // Assert
    assert_eq!(read_focus, focus(1, "s-a"), "B's read rides behind A");
    assert_eq!(asked.focus, focus(1, "s-a"));
    let follow_focus = opened.iter().find_map(|command| match command {
        GatewayCommand::OpenFollow { focus, .. } => Some(focus.clone()),
        _ => None,
    });
    assert_eq!(follow_focus, Some(focus(1, "s-a")));
    assert!(switches(&opened).is_empty(), "observing B switched nothing");
    assert_eq!(
        (next.accepted, next.current_switch_number),
        (true, 2),
        "observing advanced no switch number, so the screen's next switch is taken"
    );
}

#[tokio::test]
async fn before_any_switch_a_read_carries_switch_zero_naming_its_own_session() {
    // Arrange
    let mut link = TwoSessionLink::new();

    // Act
    let unfocused = link.focus_a_read_carries("s-b").await;
    let first = link.switch("s-a", 1).await;

    // Assert
    assert_eq!(unfocused, focus(0, "s-b"));
    assert!(first.accepted, "switch 0 is below every real switch");
}

#[tokio::test]
async fn a_switch_to_a_session_this_gateway_may_not_read_is_denied_with_nothing_sent() {
    // Arrange
    let mut link = TwoSessionLink::new();

    // Act
    let outcome = link.source.switch_focus(target("s-elsewhere"), 1).await;

    // Assert
    assert!(matches!(outcome, Err(SessionSourceError::Denied)));
    assert!(link.sent_since().is_empty());
}
