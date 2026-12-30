use super::{AGY_PLAN, Backend, InitialCatalog, SwitchboardTransport, send};
use adapter_api::transport::Response;
use agentstudio_gateway_contract::session_command_wire::{
    CommandRefusalCause as Cause, SessionCommandOutcome as Outcome, UnknownCommandCause,
};
use agentstudio_test_support::ManualLinkClock;
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc, task::Poll, time::Duration};

const PROMPT: &str = "session/ses_local/prompt";
const REFUSAL: &str = "This Mac didn't admit the session.";
const RETRY_MS: [u64; 5] = [150, 300, 500, 750, 1000];
const PENDING: Outcome = Outcome::Refused {
    reason: Cause::NotAdmitted,
};

async fn created_chat(
    outcomes: impl IntoIterator<Item = Outcome>,
) -> (SwitchboardTransport, Arc<Backend>, Arc<ManualLinkClock>) {
    let (mut client, peer) = AGY_PLAN.create(InitialCatalog::NotLoaded).await;
    let clock = Arc::new(ManualLinkClock::new());
    client.clock = clock.clone();
    peer.command_outcomes.lock().unwrap().extend(outcomes);
    (client, peer, clock)
}

fn prompt() -> Value {
    json!({"id":"msg_first","text":"first prompt"})
}

async fn assert_refusal(response: Response, reason: &str) {
    assert_eq!(response.status, 409);
    let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(body["message"], reason);
}

fn check_submissions(peer: &Backend, count: usize, parts: Value) {
    let commands = peer.commands.lock().unwrap();
    assert_eq!(commands.len(), count);
    let mut ids = BTreeSet::new();
    for command in commands.iter() {
        assert_eq!(command.target.session_id, "ses_1");
        assert_eq!(command.target.endpoint.endpoint_id, "antigravity-local");
        assert_eq!(command.request["displayAlias"], "msg_first");
        assert_eq!(
            command.request["action"],
            json!({"kind":"autoPrompt","parts":parts,"settings":{}})
        );
        let id = command.request["requestId"].as_str().unwrap();
        assert!(agentstudio_link_core::request_ids::uuid_v7(id));
        assert!(ids.insert(id), "repeated request ID {id}");
    }
}

async fn drive_retries(
    client: &SwitchboardTransport,
    peer: &Backend,
    clock: &ManualLinkClock,
    body: Value,
    delays: &[u64],
) -> Response {
    let mut submit = std::pin::pin!(send(client, PROMPT, Some(body)));
    for (index, delay) in delays.iter().copied().enumerate() {
        assert!(
            futures_util::poll!(&mut submit).is_pending(),
            "prompt ended before delay {delay} ms"
        );
        assert_eq!(peer.commands.lock().unwrap().len(), index + 1);
        clock.advance(Duration::from_millis(delay - 1));
        assert!(futures_util::poll!(&mut submit).is_pending());
        assert_eq!(
            peer.commands.lock().unwrap().len(),
            index + 1,
            "early retry"
        );
        clock.advance(Duration::from_millis(1));
    }
    let Poll::Ready(response) = futures_util::poll!(&mut submit) else {
        panic!("prompt did not settle at the final deadline")
    };
    response
}

#[tokio::test]
async fn two_admission_refusals_then_one_accepted_prompt_open_the_created_chat() {
    let (client, peer, clock) =
        created_chat([PENDING, PENDING, Outcome::OnRecord { receipt: 7 }]).await;
    let response = drive_retries(&client, &peer, &clock, prompt(), &RETRY_MS[..2]).await;
    assert_eq!(response.status, 200);
    let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(body["data"]["sessionID"], "ses_1");
    assert_eq!(body["data"]["payload"]["text"], "first prompt");
    check_submissions(&peer, 3, json!([{"kind":"text","text":"first prompt"}]));
    assert!(!client.has_home_retry());
    assert_eq!(client.lock().focused.as_ref().unwrap().session_id, "ses_1");
    let notices = client.subscribe_start().1.unwrap();
    assert!(
        std::str::from_utf8(&notices[1])
            .unwrap()
            .contains("switchboard.start.ready")
    );
    assert!(client.complete_navigation("ses_1"));
    assert!(!client.is_starting("ses_local"));
    assert!(client.waiting_writing(Some("ses_1")).is_none());
}

#[tokio::test]
async fn admission_refusal_stops_after_six_attempts() {
    let (client, peer, clock) = created_chat(vec![PENDING; 6]).await;
    let response = drive_retries(&client, &peer, &clock, prompt(), &RETRY_MS).await;
    assert_refusal(response, REFUSAL).await;
    check_submissions(&peer, 6, json!([{"kind":"text","text":"first prompt"}]));
    let state = client.lock();
    let target = state.focused.as_ref().unwrap();
    assert!(!state.core.writing().pending(target, "first prompt"));
    assert!(state.selection.attempt.is_some());
}

#[tokio::test]
async fn existing_chat_refuses_not_admitted_without_a_retry() {
    let (client, peer) = crate::opencode_transport::tests::setup_with_backend(super::driver());
    crate::opencode_transport::tests::open(&client).await;
    peer.command_outcomes.lock().unwrap().push_back(PENDING);
    let mut submit = std::pin::pin!(send(&client, "session/ses_demo/prompt", Some(prompt())));
    let Poll::Ready(response) = futures_util::poll!(&mut submit) else {
        panic!("existing chat waited for a retry")
    };
    assert_refusal(response, REFUSAL).await;
    assert_eq!(peer.commands.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn other_refusals_and_uncertain_results_never_resubmit() {
    use agstui_projection::router_reason_words::UNKNOWN_OUTCOME;
    for (outcome, message) in [
        (
            Outcome::Refused {
                reason: Cause::NoRoom,
            },
            "The queue is full.",
        ),
        (
            Outcome::Refused {
                reason: Cause::BadRequest,
            },
            "The Mac couldn't read the request.",
        ),
        (
            Outcome::Refused {
                reason: Cause::TicketRequired,
            },
            "This session needs a ticket.",
        ),
        (
            Outcome::Refused {
                reason: Cause::IdentityNotCurrent,
            },
            "This session's identity is no longer current.",
        ),
        (
            Outcome::Unknown {
                cause: UnknownCommandCause::LinkDropped,
            },
            UNKNOWN_OUTCOME,
        ),
        (
            Outcome::Unknown {
                cause: UnknownCommandCause::CallBoundPassed,
            },
            UNKNOWN_OUTCOME,
        ),
        (Outcome::CannotTellYet, UNKNOWN_OUTCOME),
        (Outcome::UnknownCommand, UNKNOWN_OUTCOME),
        (Outcome::Unreachable, UNKNOWN_OUTCOME),
        // A retired request is a different wire outcome from a pre-Router refusal.
        (Outcome::NotAdmitted, UNKNOWN_OUTCOME),
    ] {
        let (client, peer, _) = created_chat([outcome.clone()]).await;
        let mut submit = std::pin::pin!(send(&client, PROMPT, Some(prompt())));
        let Poll::Ready(response) = futures_util::poll!(&mut submit) else {
            panic!("unexpected retry for {outcome:?}")
        };
        assert_refusal(response, message).await;
        assert_eq!(peer.commands.lock().unwrap().len(), 1, "{outcome:?}");
    }
}

#[tokio::test]
async fn leaving_for_home_cancels_the_wait_before_clock_advance() {
    let (client, peer, clock) = created_chat([PENDING]).await;
    let mut submit = std::pin::pin!(send(&client, PROMPT, Some(prompt())));
    assert!(futures_util::poll!(&mut submit).is_pending());
    assert_eq!(peer.commands.lock().unwrap().len(), 1);
    client.show_home();
    let Poll::Ready(response) = futures_util::poll!(&mut submit) else {
        panic!("leaving for Home did not retire the pending retry")
    };
    assert_ne!(response.status, 200);
    clock.advance(Duration::from_millis(2700));
    assert_eq!(peer.commands.lock().unwrap().len(), 1);
    assert!(client.subscribe_start().1.is_none());
}

#[tokio::test]
async fn prompt_retry_reuses_the_prepared_attachment_without_a_second_upload() {
    use super::ClientTool;
    const HANDLE: &str = "01938a3e-7c2d-7a11-8b22-334455667741";
    let (client, peer, clock) = created_chat([PENDING, Outcome::OnRecord { receipt: 3 }]).await;
    let client = client.with_attachment_digest(|_| "a".repeat(64));
    let mut caps = peer.catalog.clone().unwrap();
    caps.can.attach = caps.can.change_settings;
    caps.attachments.media_types = vec!["image/png".into()];
    caps.attachments.max_bytes = 1024;
    *peer.catalog_override.lock().unwrap() = Some(caps);
    client.load_focused_choices("ses_1").await;
    peer.upload_replies.lock().unwrap().push_back(Some(json!({
        "kind":"attachmentStored","attachmentId":HANDLE,"bytes":3,"expiresAtMs":600000
    })));
    let mut body = prompt();
    body["files"] = json!([{"name":"photo.png","uri":"data:image/png;base64,AAAA"}]);
    let response = drive_retries(&client, &peer, &clock, body, &RETRY_MS[..1]).await;
    assert_eq!(response.status, 200);
    assert_eq!(client.take_upload_result(), Some(("ses_1".into(), true)));
    check_submissions(
        &peer,
        2,
        json!([
            {"kind":"text","text":"first prompt"},
            {"kind":"attachment","attachmentId":HANDLE}
        ]),
    );
    let tools = peer.tools.lock().unwrap();
    assert!(
        matches!(tools.as_slice(),[
        ClientTool::SessionStartOptions{..},
        ClientTool::SessionAttachmentBegin{target,name,..}
    ] if target.session_id=="ses_1" && name=="photo.png"),
        "{tools:?}"
    );
}

#[tokio::test]
async fn an_uncertain_retry_stops_even_with_admission_attempts_left() {
    let (client, peer, clock) = created_chat([PENDING, Outcome::CannotTellYet]).await;
    let response = drive_retries(&client, &peer, &clock, prompt(), &RETRY_MS[..1]).await;
    assert_refusal(
        response,
        agstui_projection::router_reason_words::UNKNOWN_OUTCOME,
    )
    .await;
    check_submissions(&peer, 2, json!([{"kind":"text","text":"first prompt"}]));
    let state = client.lock();
    assert!(
        state
            .core
            .writing()
            .pending(state.focused.as_ref().unwrap(), "first prompt")
    );
}

#[tokio::test]
async fn losing_admission_wakes_the_prompt_without_another_send() {
    use agentstudio_gateway_contract::observation_records::{EndReason, SessionObservation};
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        task::{Context, Wake, Waker},
    };

    struct WakeFlag(AtomicBool);
    impl Wake for WakeFlag {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    for ending in [EndReason::Lost, EndReason::NotAdmitted] {
        let (client, peer, _) = created_chat([PENDING]).await;
        crate::opencode_transport::tests::get(&client, "session/ses_1/message").await;
        let generation = client.lock().generation;
        let mut submit = std::pin::pin!(send(&client, PROMPT, Some(prompt())));
        let flag = Arc::new(WakeFlag(AtomicBool::new(false)));
        let waker = Waker::from(flag.clone());
        let mut cx = Context::from_waker(&waker);
        assert!(submit.as_mut().poll(&mut cx).is_pending());
        flag.0.store(false, Ordering::SeqCst);
        client
            .apply_event(generation, SessionObservation::Ended(ending))
            .unwrap();
        assert!(flag.0.load(Ordering::SeqCst));
        let Poll::Ready(response) = submit.as_mut().poll(&mut cx) else {
            panic!("wait survived loss of admission")
        };
        assert_refusal(response, REFUSAL).await;
        assert_eq!(peer.commands.lock().unwrap().len(), 1);
    }
}
