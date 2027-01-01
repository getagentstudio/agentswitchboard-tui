use super::*;
use agentstudio_gateway_contract::session_list_wire::DirectoryRead;
use agentstudio_gateway_core::remote::central_session_list::{
    CentralListError, CentralSessionListSource,
};
use central_link_protocol::LinkCallRefusal;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn reconnect_and_picker_open_one_catchup_page_when_page_one_overlaps() {
    let central = central_listing(vec![
        page(vec![summary(1, MACHINE, "first")], true),
        page(vec![summary(2, MACHINE, "tail")], false),
        page(
            vec![
                summary(3, MACHINE, "elsewhere"),
                summary(1, MACHINE, "first"),
            ],
            true,
        ),
        page(
            vec![
                summary(4, MACHINE, "another"),
                summary(3, MACHINE, "elsewhere"),
            ],
            true,
        ),
        // An interrupted membership walk must not borrow the cached completeness.
        page(vec![summary(5, MACHINE, "first")], true),
        page(vec![summary(5, MACHINE, "first")], true),
        page(vec![summary(5, MACHINE, "first")], true),
        page(vec![summary(6, MACHINE, "last")], false),
    ])
    .await;
    let clock = Arc::new(ManualLinkClock::at_unix_ms(1));
    let client = Arc::new(crate::desktop_central_transport::desktop_client(
        central.settings(),
        clock.clone(),
    ));
    let addresses = ReplaceableLinkSessions::default();
    let list = PersonLinkSessionList::new(
        client,
        addresses.clone(),
        machine_routes(),
        MACHINE.parse().unwrap(),
        clock,
    );
    let read = |mode| list.directory(mode, CancellationToken::new());
    let cold = read(DirectoryRead::Cached).await.unwrap();
    assert!(cold.partial && cold.sessions.is_empty());
    assert!(central.calls().is_empty());
    let (start, reply) = tokio::join!(list.initial_refresh(), read(DirectoryRead::AwaitInitial));
    start.unwrap();
    assert_eq!(reply.unwrap().sessions.len(), 2);
    assert_eq!(read(DirectoryRead::Cached).await.unwrap().sessions.len(), 2);
    assert_eq!(central.calls().len(), 2);
    for (expected, id) in [(3, "elsewhere"), (4, "another")] {
        let list = read(DirectoryRead::Catchup).await.unwrap();
        assert_eq!(central.calls().len(), expected);
        assert!(
            !list.partial,
            "a catch-up must keep the completed directory"
        );
        assert!(!read(DirectoryRead::Cached).await.unwrap().partial);
        assert_eq!(list.sessions[0].session_id, id);
        assert!(list.sessions.iter().any(|s| s.session_id == "tail"));
    }
    let interrupted = read(DirectoryRead::Membership).await.unwrap();
    assert!(interrupted.partial);
    assert!(interrupted.sessions.iter().any(|s| s.session_id == "tail"));
    assert_eq!(central.calls().len(), 6);
    let verified = read(DirectoryRead::Membership).await.unwrap();
    assert!(!verified.partial);
    assert_eq!(central.calls().len(), 8);
    assert_eq!(
        verified
            .sessions
            .iter()
            .map(|s| s.session_id.as_str())
            .collect::<Vec<_>>(),
        ["first", "last"]
    );
}

type PageResult = Result<PersonSessionPage, LinkCallRefusal>;

async fn scripted_directory(script: Vec<PageResult>) -> (FakePersonCentral, PersonLinkSessionList) {
    let replies = Mutex::new(script.into_iter());
    let central = FakePersonCentral::start(
        Arc::new(move |call| {
            let CentralCall::ListPersonSessions(request) = call else {
                panic!("unexpected RPC")
            };
            match replies.lock().unwrap().next().expect("unexpected page") {
                Err(reason) => TypedCallResult::Refused { reason },
                Ok(body) => TypedCallResult::Answered {
                    reply: ListPersonSessionsRpc::reply(Envelope {
                        target: request.target.clone(),
                        body,
                    }),
                },
            }
        }),
        Some(LINK_SUBPROTOCOL),
        AfterReply::KeepOpen,
    )
    .await;
    let clock = Arc::new(ManualLinkClock::at_unix_ms(1));
    let client = Arc::new(crate::desktop_central_transport::desktop_client(
        central.settings(),
        clock.clone(),
    ));
    let list = PersonLinkSessionList::new(
        client,
        Default::default(),
        machine_routes(),
        MACHINE.parse().unwrap(),
        clock,
    );

    (central, list)
}

fn first_page() -> PageResult {
    Ok(page(vec![summary(1, MACHINE, "first")], true))
}

fn last_page() -> PageResult {
    Ok(page(vec![summary(2, MACHINE, "tail")], false))
}

#[tokio::test]
async fn healthy_catchup_restores_complete_coverage_after_an_outage() {
    use DirectoryRead::*;
    let (central, list) = scripted_directory(vec![
        first_page(),
        last_page(),
        Err(LinkCallRefusal::CentralFault),
        first_page(),
    ])
    .await;
    let read = |mode| list.directory(mode, CancellationToken::new());
    let original = read(AwaitInitial).await.unwrap();
    assert!(!original.partial);
    assert!(read(Catchup).await.is_err());
    assert!(!read(Cached).await.unwrap().partial);
    assert_eq!(central.calls().len(), 3);
    let recovered = read(Catchup).await.unwrap();
    assert!(!recovered.partial);
    assert_eq!(recovered, original);
    assert_eq!(read(Cached).await.unwrap(), original);
    assert_eq!(central.calls().len(), 4);
}

#[tokio::test]
async fn fresh_screen_keeps_the_complete_tail_and_fetches_new_chats_after_an_outage() {
    use DirectoryRead::*;
    let (central, list) = scripted_directory(vec![
        first_page(),
        last_page(),
        Err(LinkCallRefusal::CentralFault),
        Ok(page(
            vec![summary(3, MACHINE, "new"), summary(1, MACHINE, "first")],
            true,
        )),
    ])
    .await;
    let read = |mode| list.directory(mode, CancellationToken::new());
    let original = read(AwaitInitial).await.unwrap();
    assert!(!original.partial);
    assert!(read(Catchup).await.is_err());

    let boot = read(Cached).await.unwrap();
    for _ in 0..4 {
        assert_eq!(read(AwaitInitial).await.unwrap(), boot);
    }
    assert_eq!(central.calls().len(), 3);
    assert!(!boot.partial);
    assert_eq!(boot, original);

    let updated = read(Catchup).await.unwrap();
    assert!(!updated.partial);
    assert_eq!(updated.sessions[0].session_id, "new");
    assert_eq!(&updated.sessions[1..], original.sessions);
    assert_eq!(read(Cached).await.unwrap(), updated);
    assert_eq!(central.calls().len(), 4);
}

#[tokio::test]
async fn fresh_screen_can_discover_the_first_chat_after_an_outage() {
    use DirectoryRead::*;
    let (central, list) = scripted_directory(vec![
        Ok(page(vec![], false)),
        Err(LinkCallRefusal::CentralFault),
        Ok(page(vec![summary(1, MACHINE, "new")], false)),
    ])
    .await;
    let read = |mode| list.directory(mode, CancellationToken::new());
    let empty = read(AwaitInitial).await.unwrap();
    assert!(empty.sessions.is_empty() && !empty.partial);
    assert!(read(Catchup).await.is_err());

    let boot = read(Cached).await.unwrap();
    assert_eq!(read(AwaitInitial).await.unwrap(), boot);
    assert_eq!(central.calls().len(), 2);
    assert!(!boot.partial);
    assert_eq!(boot, empty);

    let updated = read(Catchup).await.unwrap();
    assert!(!updated.partial);
    assert_eq!(updated.sessions.len(), 1);
    assert_eq!(updated.sessions[0].session_id, "new");
    assert_eq!(read(Cached).await.unwrap(), updated);
    assert_eq!(central.calls().len(), 3);
}

#[tokio::test]
async fn truncated_startup_publishes_rows_and_retries_until_the_tail() {
    use DirectoryRead::*;
    let (central, list) =
        scripted_directory(vec![first_page(), first_page(), first_page(), last_page()]).await;
    let read = |mode| list.directory(mode, CancellationToken::new());
    let truncated = read(AwaitInitial).await.unwrap();
    assert!(truncated.partial);
    assert_eq!(truncated.sessions.len(), 1);
    assert_eq!(read(Cached).await.unwrap(), truncated);
    assert_eq!(central.calls().len(), 2);
    let full = read(AwaitInitial).await.unwrap();
    assert!(!full.partial);
    assert_eq!(full.sessions[1].session_id, "tail");
    assert_eq!(read(AwaitInitial).await.unwrap(), full);
    assert_eq!(central.calls().len(), 4);
}

#[tokio::test]
async fn membership_after_an_outage_evicts_only_when_the_walk_finishes() {
    use DirectoryRead::*;
    let (central, list) = scripted_directory(vec![
        first_page(),
        last_page(),
        Err(LinkCallRefusal::CentralFault),
        first_page(),
        Ok(page(vec![summary(1, MACHINE, "first")], false)),
    ])
    .await;
    let read = |mode| list.directory(mode, CancellationToken::new());
    assert_eq!(read(AwaitInitial).await.unwrap().sessions.len(), 2);
    assert!(read(Catchup).await.is_err());
    assert_eq!(read(Catchup).await.unwrap().sessions[1].session_id, "tail");
    let verified = read(Membership).await.unwrap();
    assert!(!verified.partial);
    assert_eq!(verified.sessions.len(), 1);
    assert_eq!(verified.sessions[0].session_id, "first");
    assert_eq!(read(Cached).await.unwrap(), verified);
    assert_eq!(central.calls().len(), 5);
}

#[tokio::test]
async fn queued_picker_page_after_failed_startup_leaves_the_tail_retryable() {
    use DirectoryRead::*;
    let (central, list) = scripted_directory(vec![
        Err(LinkCallRefusal::CentralFault),
        first_page(),
        first_page(),
        last_page(),
    ])
    .await;
    let read = |mode| list.directory(mode, CancellationToken::new());
    let (startup, picker) = tokio::join!(biased; read(AwaitInitial), read(Catchup));
    assert_eq!(startup, Err(CentralListError::Refused("central-fault")));
    let head = picker.unwrap();
    assert!(head.partial);
    assert_eq!(head.sessions.len(), 1);
    assert_eq!(read(Cached).await.unwrap(), head);
    assert_eq!(central.calls().len(), 2);
    let full = read(AwaitInitial).await.unwrap();
    assert!(!full.partial);
    assert_eq!(full.sessions[1].session_id, "tail");
    assert_eq!(central.calls().len(), 4);
}

#[tokio::test]
async fn failed_startup_retries_once_for_concurrent_readers_and_finds_the_tail() {
    let (central, list) = scripted_directory(vec![
        Err(LinkCallRefusal::CentralFault),
        Err(LinkCallRefusal::NotPermitted),
        first_page(),
        first_page(),
        last_page(),
    ])
    .await;
    let read = |mode| list.directory(mode, CancellationToken::new());
    assert_eq!(
        list.initial_refresh().await,
        Err(CentralListError::Refused("central-fault"))
    );
    assert_eq!(
        read(DirectoryRead::Cached).await,
        Err(CentralListError::Refused("central-fault"))
    );
    assert_eq!(central.calls().len(), 1);
    assert_eq!(
        read(DirectoryRead::AwaitInitial).await,
        Err(CentralListError::Refused("not-permitted"))
    );
    assert_eq!(
        read(DirectoryRead::Cached).await,
        Err(CentralListError::Refused("not-permitted"))
    );
    assert_eq!(central.calls().len(), 2);
    let partial = read(DirectoryRead::Catchup).await.unwrap();
    assert!(partial.partial);
    assert_eq!(partial.sessions.len(), 1);
    assert_eq!(central.calls().len(), 3);
    let (first, second) = tokio::join!(
        read(DirectoryRead::AwaitInitial),
        read(DirectoryRead::AwaitInitial)
    );
    let full = first.unwrap();
    assert_eq!(second.unwrap(), full);
    assert!(!full.partial);
    assert_eq!(
        full.sessions
            .iter()
            .map(|s| s.session_id.as_str())
            .collect::<Vec<_>>(),
        ["first", "tail"]
    );
    assert_eq!(read(DirectoryRead::Cached).await.unwrap(), full);
    assert_eq!(read(DirectoryRead::AwaitInitial).await.unwrap(), full);
    assert_eq!(central.calls().len(), 5);
}

#[tokio::test]
async fn failed_initial_refresh_recovers_via_await_initial_and_clears_initial_error() {
    use DirectoryRead::*;
    let (central, list) = scripted_directory(vec![
        Err(LinkCallRefusal::CentralFault),
        first_page(),
        last_page(),
    ])
    .await;
    let read = |mode| list.directory(mode, CancellationToken::new());
    assert_eq!(
        list.initial_refresh().await,
        Err(CentralListError::Refused("central-fault"))
    );
    assert_eq!(
        read(Cached).await,
        Err(CentralListError::Refused("central-fault"))
    );
    assert_eq!(central.calls().len(), 1);

    let recovered = read(AwaitInitial).await.unwrap();
    assert!(!recovered.partial);
    assert_eq!(
        recovered
            .sessions
            .iter()
            .map(|s| s.session_id.as_str())
            .collect::<Vec<_>>(),
        ["first", "tail"]
    );
    assert_eq!(central.calls().len(), 3);

    // Subsequent Cached read sees the cleared error and loaded sessions with 0 extra Central calls.
    assert_eq!(read(Cached).await.unwrap(), recovered);
    assert_eq!(central.calls().len(), 3);
}

#[path = "catchup_overlap_test.rs"]
mod catchup_overlap;
