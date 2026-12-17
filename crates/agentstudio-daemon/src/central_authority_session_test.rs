use super::*;
use crate::central_authority_feed::tests::{
    membership, person, push, ready, sync_id, v7_text, whole_snapshot,
};
use crate::person_authority_settings::tests::settings;
use agentstudio_link_quiche::ManualLinkClock;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role};
use workspace_capability_ticket::ValidatedTicketKeySet;

fn fenced(clock: &ManualLinkClock) -> DaemonAuthority {
    DaemonAuthority::new(
        std::sync::Arc::new(clock.clone()),
        v7_text(0x41, 0).parse().unwrap(),
        v7_text(0x31, 0).parse().unwrap(),
        ValidatedTicketKeySet::try_new(0, []).unwrap(),
        Default::default(),
    )
}

#[test]
fn scope_checks_both_snapshot_and_push_even_after_ready() {
    let id = sync_id(0);
    let other = FeedScopeExpectation::SinglePerson(v7_text(0x21, 1).parse().unwrap());
    let mut budget = SyncBudget::default();
    for frame in [
        TicketAuthorityFeedFrame::SyncChunk(whole_snapshot(&id)),
        push(
            &id,
            1,
            AuthorityDelta::Floor {
                floor: membership(2, true),
            },
        ),
    ] {
        assert_eq!(
            budget.account(&frame, other, false),
            Err(LinkLoss::ScopePersonMismatch)
        );
        for scope in [
            FeedScopeExpectation::AnyMachineMember,
            FeedScopeExpectation::SinglePerson(person()),
        ] {
            assert_eq!(budget.account(&frame, scope, true), Ok(()));
        }
    }
}

#[test]
fn aggregate_bounds_accept_the_last_unit_and_reject_one_more() {
    let mut budget = SyncBudget::default();
    for _ in 0..16 {
        budget.account_bytes(1024 * 1024).unwrap();
    }
    assert_eq!(budget.account_bytes(1), Err(LinkLoss::SyncLimit));
    let id = sync_id(0);
    let scope = FeedScopeExpectation::SinglePerson(person());
    let frame = push(
        &id,
        1,
        AuthorityDelta::Floor {
            floor: membership(2, false),
        },
    );
    for mut budget in [
        SyncBudget {
            floors: 65535,
            ..Default::default()
        },
        SyncBudget {
            events: 16383,
            ..Default::default()
        },
    ] {
        budget.account(&frame, scope, true).unwrap();
        assert_eq!(
            budget.account(&frame, scope, true),
            Err(LinkLoss::SyncLimit)
        );
    }
    let mut budget = SyncBudget {
        keys: MAX_PUBLISHED_TICKET_KEYS,
        ..Default::default()
    };
    assert_eq!(
        budget.account(
            &TicketAuthorityFeedFrame::SyncChunk(whole_snapshot(&id)),
            scope,
            true
        ),
        Err(LinkLoss::SyncLimit)
    );
}

type Socket = WebSocketStream<tokio::io::DuplexStream>;
async fn pair() -> (Socket, Socket) {
    let (a, b) = tokio::io::duplex(65536);
    (
        WebSocketStream::from_raw_socket(a, Role::Client, Some(socket_config())).await,
        WebSocketStream::from_raw_socket(b, Role::Server, None).await,
    )
}

#[tokio::test]
async fn edge_pongs_cannot_extend_the_absolute_sync_deadline() {
    let clock = ManualLinkClock::at_unix_ms(1796691000000);
    let authority = fenced(&clock);
    let (client, mut server) = pair().await;
    let target = settings();
    let mut session = Box::pin(run_session(
        client,
        &target.target_machine_id,
        &authority,
        FeedScopeExpectation::SinglePerson(person()),
        |_| panic!("never ready"),
    ));
    assert!(futures_util::poll!(&mut session).is_pending());
    for _ in 0..29 {
        clock.advance(Duration::from_secs(1));
        server.send(Message::text("pong")).await.unwrap();
        assert!(futures_util::poll!(&mut session).is_pending());
    }
    clock.advance(Duration::from_secs(1));
    assert_eq!(
        futures_util::poll!(&mut session),
        std::task::Poll::Ready(Err(LinkLoss::SyncTimedOut))
    );
    assert_eq!(authority.fence().feed_epoch, None);
}

#[tokio::test]
async fn cold_wake_closes_admission_before_session_returns() {
    let clock = ManualLinkClock::at_unix_ms(1796691000000);
    let authority = fenced(&clock);
    let (client, mut server) = pair().await;
    let target = settings();
    let mut session = Box::pin(run_session(
        client,
        &target.target_machine_id,
        &authority,
        FeedScopeExpectation::SinglePerson(person()),
        |_| None,
    ));
    assert!(futures_util::poll!(&mut session).is_pending());
    let first = server.next().await.unwrap().unwrap();
    let LinkFrame::Data(DataFrame::SubscribeTicketAuthority(subscription)) =
        decode_text(first.to_text().unwrap(), FrameDirection::ToCentral).unwrap()
    else {
        panic!()
    };
    let id = subscription.sync_id;
    for frame in [
        TicketAuthorityFeedFrame::SyncChunk(whole_snapshot(&id)),
        ready(&id, 0),
    ] {
        let text = encode_text(
            &LinkFrame::Data(DataFrame::from(frame)),
            FrameDirection::ToRouter,
        )
        .unwrap();
        server.send(Message::text(text)).await.unwrap();
    }
    assert!(futures_util::poll!(&mut session).is_pending());
    assert!(authority.fence().feed_epoch.is_some());
    server
        .close(Some(CloseFrame {
            code: 1011.into(),
            reason: "resync".into(),
        }))
        .await
        .unwrap();
    assert_eq!(session.await, Err(LinkLoss::CloseCode(1011)));
    assert!(authority.fence().feed_epoch.is_none());
}
