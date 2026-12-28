use super::*;

#[tokio::test]
async fn starting_codex_is_distinct_from_opening_an_existing_chat() {
    let (transport, backend) = crate::opencode_transport::tests::setup();
    let input = serde_json::from_value(
        json!({"id":"local","agent":"Codex · Auto","model":{"providerID":"codex","id":"default"}}),
    )
    .unwrap();
    let options = serde_json::from_value(json!({
        "agents":[{"agentProgram":"codex","endpoint":{"serviceId":"00000000-0000-4000-8000-000000000001","endpointId":"codex-local"},"modes":[],"models":[],"catalogue":"none"}],
        "folders":["/demo"],"foldersTruncated":false
    })).unwrap();
    let response = transport
        .start_request(&input, "m".into(), "w".into(), None, &options)
        .unwrap_err();
    let body: serde_json::Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(
        body["message"],
        "Codex sessions can't be started from here yet."
    );
    assert!(backend.starts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn pending_start_notices_belong_to_one_subscription_and_the_same_focus() {
    use crate::{
        opencode_transport::tests::{event, open, send, setup_with_backend},
        route_backend::Backend,
    };
    for leave in [false, true] {
        let (client, peer) = setup_with_backend(Backend {
            create_child: true,
            ..crate::session_settings::tests::driver()
        });
        open(&client).await;
        client.show_home();
        let create = json!({"id":"ses_local","agent":"Claude · Code","model":{"providerID":"claude","id":"a"}});
        assert_eq!(send(&client, "session", Some(create)).await.status, 200);
        let first = send(
            &client,
            "session/ses_local/prompt",
            Some(json!({"text":"first"})),
        )
        .await;
        assert_eq!(first.status, 200);
        assert!(matches!(
            client.lock().selection.provisional,
            Some(ProvisionalTab::AwaitingEvents(_))
        ));
        if leave {
            client.show_home();
            assert!(client.lock().selection.provisional.is_none());
        }
        let mut stream = send(&client, "event", None).await;
        event(&mut stream, "server.connected").await;
        if !leave {
            let created = event(&mut stream, "session.created").await;
            assert_eq!(created["data"]["sessionID"], "ses_1");
            let ready = event(&mut stream, "switchboard.start.ready").await;
            assert_eq!(ready["data"]["alias"], "ses_local");
            assert_eq!(ready["data"]["sessionID"], "ses_1");
        }
        assert!(client.subscribe_start().1.is_none());
        assert!(client.lock().selection.provisional.is_none());
        assert_eq!(peer.commands.lock().unwrap().len(), 1);
        assert_eq!(peer.starts.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn queued_admission_resolves_after_the_tab_changes_id() {
    use crate::{
        opencode_transport::tests::{open, send, setup_with_backend},
        route_backend::Backend,
    };
    let (client, peer) = setup_with_backend(Backend {
        create_child: true,
        ..crate::session_settings::tests::driver()
    });
    open(&client).await;
    client.show_home();
    let create =
        json!({"id":"ses_local","agent":"Claude · Code","model":{"providerID":"claude","id":"a"}});
    assert_eq!(send(&client, "session", Some(create)).await.status, 200);
    let queued = send(
        &client,
        "session/ses_local/prompt",
        Some(json!({"text":"second","id":"msg_second"})),
    );
    assert_eq!(
        send(
            &client,
            "session/ses_local/prompt",
            Some(json!({"text":"first"}))
        )
        .await
        .status,
        200
    );
    assert!(client.complete_navigation("ses_1"));
    assert!(!client.is_starting("ses_local"));
    assert_eq!(queued.await.status, 200);
    client.show_home();
    assert!(client.open_session("ses_demo").await);
    assert_eq!(
        send(
            &client,
            "session/ses_local/prompt",
            Some(json!({"text":"stale"}))
        )
        .await
        .status,
        409
    );
    let commands = peer.commands.lock().unwrap();
    assert_eq!(commands.len(), 2);
    assert!(
        commands
            .iter()
            .all(|command| command.target.session_id == "ses_1")
    );
}

#[tokio::test]
async fn recovery_unknown_start_returns_continuation() {
    use crate::opencode_transport::tests::{open, send, setup_with_backend};
    let (t, peer) = setup_with_backend(crate::session_settings::tests::driver());
    open(&t).await;
    t.show_home();
    t.defer_chat_typing("local", "first".into(), " second".into());
    let body =
        json!({"id":"local","agent":"Claude · Code","model":{"providerID":"claude","id":"a"}});
    assert_eq!(send(&t, "session", Some(body)).await.status, 400);
    assert_eq!(peer.starts.lock().unwrap().len(), 1);
    assert_eq!(t.waiting_writing(None).unwrap().text, " second");
}
