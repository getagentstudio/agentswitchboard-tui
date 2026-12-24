use super::*;
use crate::{
    manual_clock_test::ManualLinkClock,
    remote::{link_page_calls::tests::target, link_session_addresses::FixedLinkSessions},
};
use agentstudio_gateway_contract::session_command_wire::{
    SessionCommandOutcome, UnknownCommandCause,
};
use agentstudio_link_core::{GatewayCommand, GatewayOutput};
use agentstudio_link_wire::{CommandReply, CommandWireOutcome, RouterReply};
use serde_json::json;
use std::time::Duration;

const REQUEST_ID: &str = "01936b2e-1a2b-7c3d-8e4f-000000000002";

fn link_session() -> agentstudio_link_wire::SessionRef {
    agentstudio_link_wire::SessionRef {
        session_id: "native/thread".into(),
        history: 2,
    }
}

fn connected_source() -> (
    LinkSessionSource<crate::ports::task_spawner::tests::TestSpawner>,
    Arc<ManualLinkClock>,
    tokio::sync::mpsc::UnboundedReceiver<GatewayCommand>,
) {
    let clock = Arc::new(ManualLinkClock::at_unix_ms(1_800_000_000_000));
    let (sent, commands) = tokio::sync::mpsc::unbounded_channel();
    let source = LinkSessionSource::new(
        Arc::new(move |command| {
            sent.send(command).unwrap();
        }),
        futures_util::stream::pending(),
        Arc::new(FixedLinkSessions::new([(target(), link_session())])),
    )
    .with_command_driving(clock.clone(), Some(ConnectionNumber(1)));
    (source, clock, commands)
}

fn submit(action: serde_json::Value) -> DrivingCall {
    DrivingCall::Submit {
        target: target(),
        request: serde_json::from_value(json!({"requestId":REQUEST_ID,"action":action})).unwrap(),
    }
}

#[tokio::test]
async fn link_and_caller_expire_each_action_at_the_same_deadline() {
    for (action, seconds) in [
        (json!({"kind":"compactSession"}), 65),
        (json!({"kind":"closeSession"}), 65),
        (json!({"kind":"archiveSession"}), 65),
        (json!({"kind":"sideChat","question":"why?"}), 65),
        (json!({"kind":"closeSideChat","sideChatId":"chat"}), 65),
        (json!({"kind":"forkSession"}), 65),
        (json!({"kind":"renameSession","title":"title"}), 10),
        (json!({"kind":"rewindSession"}), 10),
        (json!({"kind":"resumeQueue"}), 10),
    ] {
        let (source, clock, mut commands) = connected_source();
        let mut waiting = std::pin::pin!(source.drive_on_link(submit(action.clone())));
        assert!(futures_util::poll!(&mut waiting).is_pending());
        assert!(matches!(
            commands.try_recv(),
            Ok(GatewayCommand::SendCommandCall { .. })
        ));
        let owner = source.driving.get().unwrap();
        let status = owner.ask_status(link_session(), Uuid::parse_str(REQUEST_ID).unwrap());

        clock.advance(Duration::from_secs(seconds - 1));
        owner.tick_now();
        assert_eq!(
            status.borrow().outcome,
            SessionCommandOutcome::InFlight,
            "{action}"
        );
        assert!(futures_util::poll!(&mut waiting).is_pending(), "{action}");

        clock.advance(Duration::from_secs(1));
        let std::task::Poll::Ready(Ok(result)) = futures_util::poll!(&mut waiting) else {
            panic!("no answer for {action} at {seconds}s")
        };
        let expired = SessionCommandOutcome::Unknown {
            cause: UnknownCommandCause::CallBoundPassed,
        };
        assert_eq!(result.outcome, expired, "{action}");
        assert_eq!(status.borrow().outcome, expired, "{action}");
        assert!(commands.try_recv().is_err());
    }
}

#[tokio::test]
async fn a_side_chat_keeps_its_live_call_and_returns_the_answer_after_twenty_five_seconds() {
    let (source, clock, mut commands) = connected_source();
    let action = json!({"kind":"sideChat","question":"why?"});
    let mut waiting = std::pin::pin!(source.drive_on_link(submit(action)));
    assert!(futures_util::poll!(&mut waiting).is_pending());
    let GatewayCommand::SendCommandCall { connection, call } = commands.try_recv().unwrap() else {
        panic!("missing submit")
    };
    let owner = source.driving.get().unwrap();
    clock.advance(Duration::from_secs(25));
    owner.tick_now();
    assert!(futures_util::poll!(&mut waiting).is_pending());
    let status = owner.ask_status(link_session(), Uuid::parse_str(REQUEST_ID).unwrap());
    assert_eq!(status.borrow().outcome, SessionCommandOutcome::InFlight);
    let reply = json!({"kind":"answered","ending":{"kind":"sideChatAnswered","eventNumber":42,"sideChatId":"chat","answerMarkdown":"because"}});
    owner.on_output(&GatewayOutput::CommandReply {
        connection,
        reply: CommandReply {
            request_id: call.request_id,
            outcome: CommandWireOutcome::Answered(
                RouterReply::new(serde_json::to_vec(&reply).unwrap()).unwrap(),
            ),
        },
    });
    let result = waiting.await.unwrap();
    assert_eq!(
        result.outcome,
        SessionCommandOutcome::OnRecord { receipt: 42 }
    );
    assert_eq!(result.router_reply, Some(reply));
    assert!(commands.try_recv().is_err());
}
