use super::*;
use crate::{
    manual_clock_test::ManualLinkClock,
    remote::{link_page_calls::tests::target, link_session_addresses::FixedLinkSessions},
};
use agentstudio_gateway_contract::session_command_wire::SessionCommandOutcome;
use agentstudio_link_core::{GatewayCommand, GatewayOutput};
use agentstudio_link_wire::{CommandReply, CommandWireOutcome, RouterReply};
use serde_json::json;
use std::time::Duration;

#[tokio::test]
async fn a_side_chat_keeps_its_live_call_and_returns_the_answer_after_twenty_five_seconds() {
    let clock = Arc::new(ManualLinkClock::at_unix_ms(1_800_000_000_000));
    let (sent, mut commands) = tokio::sync::mpsc::unbounded_channel();
    let session = agentstudio_link_wire::SessionRef {
        session_id: "native/thread".into(),
        history: 2,
    };
    let source = LinkSessionSource::<crate::ports::task_spawner::tests::TestSpawner>::new(
        Arc::new(move |command| {
            sent.send(command).unwrap();
        }),
        futures_util::stream::pending(),
        Arc::new(FixedLinkSessions::new([(target(), session)])),
    )
    .with_command_driving(clock.clone(), Some(ConnectionNumber(1)));
    let request = json!({"requestId":"01936b2e-1a2b-7c3d-8e4f-000000000002","action":{"kind":"sideChat","question":"why?"}});
    let mut waiting = std::pin::pin!(source.drive_on_link(DrivingCall::Submit {
        target: target(),
        request: serde_json::from_value(request).unwrap()
    }));
    assert!(futures_util::poll!(&mut waiting).is_pending());
    let GatewayCommand::SendCommandCall { connection, call } = commands.try_recv().unwrap() else {
        panic!("missing submit")
    };
    let owner = source.driving.get().unwrap();
    clock.advance(Duration::from_secs(25));
    owner.tick_now();
    assert!(futures_util::poll!(&mut waiting).is_pending());
    let status = owner.ask_status(
        agentstudio_link_wire::SessionRef {
            session_id: "native/thread".into(),
            history: 2,
        },
        Uuid::parse_str("01936b2e-1a2b-7c3d-8e4f-000000000002").unwrap(),
    );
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
