use super::*;
use crate::{
    opencode_transport::tests::{open, send, setup_with_backend},
    route_backend::Backend,
};
use agentstudio_test_support::ManualLinkClock;
use serde_json::json;
use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;
const ID: &str = "01938a3e-7c2d-7a11-8b22-334455667741";
const PATH: &str = "session/ses_demo/prompt";
fn backend() -> Backend {
    Backend{
        catalog:Some(serde_json::from_value(json!({
            "agentProgram":"claude","state":"notLoaded","workingDirectory":"/demo","current":{},
            "models":[],"modes":[],"skills":[],"commands":[],
            "attachments":{"mediaTypes":["image/png"],"maxBytes":10485760,"maxCount":32,"measured":true},
            "can":{"changeSettings":{"yes":true},"attach":{"no":"notLoaded"},"findFiles":{"yes":true},"fork":{"yes":true},"compact":{"yes":true}}
        })).unwrap()),..Default::default()
    }
}
async fn setup() -> (SwitchboardTransport, Arc<Backend>) {
    let (t, b) = setup_with_backend(backend());
    let t = t.with_attachment_digest(|_| "a".repeat(64));
    open(&t).await;
    // The NotLoaded fixture warms its picker during open. Verify that one
    // read separately so the upload assertions include every subsequent call.
    let initial = std::mem::take(&mut *b.tools.lock().unwrap());
    assert!(
        matches!(initial.as_slice(), [ClientTool::SessionStartOptions { workspace_id, .. }] if workspace_id == ID),
        "{initial:?}"
    );
    (t, b)
}
fn file(name: &str, media: &str, size: usize) -> Value {
    json!({"name":name,"uri":format!("data:{media};base64,{}","A".repeat(size))})
}
fn stage(received: usize) -> Value {
    json!({"kind":"staging","address":{"machineId":ID,"sessionId":"ses_demo","attachmentGeneration":1},"stageId":ID,"receivedBytes":received,"expiresAtMs":600000})
}
fn stored(size: usize) -> Value {
    json!({"kind":"attachmentStored","attachmentId":ID,"bytes":size,"expiresAtMs":600000})
}
#[tokio::test]
async fn lost_finalize_rebegins_with_the_same_identity_without_reappending_or_reprompting() {
    let (t, b) = setup().await;
    let n = ATTACHMENT_PIECE_BYTES;
    b.upload_replies.lock().unwrap().extend([
        Some(stage(0)),
        Some(stage(n)),
        Some(stage(n + 4)),
        None,
        Some(stored((n + 4) * 3 / 4)),
    ]);
    let result = send(
        &t,
        PATH,
        Some(json!({"text":"check","files":[file("/private/test/one.png","image/png",n+4)]})),
    )
    .await;
    assert_eq!(result.status, 200);
    let tools = b.tools.lock().unwrap();
    assert!(matches!(tools.as_slice(),[
        ClientTool::SessionAttachmentBegin{request_id:first,name,..},
        ClientTool::SessionAttachmentAppend{offset:0,piece,..},
        ClientTool::SessionAttachmentAppend{offset,..},
        ClientTool::SessionAttachmentFinalize{..},
        ClientTool::SessionAttachmentBegin{request_id:second,..}
    ] if first==second && name=="one.png" && piece.len()==n && *offset==n as u64));
    let commands = b.commands.lock().unwrap();
    assert_eq!(commands.len(), 1);
    assert_eq!(
        commands[0].request["action"]["parts"],
        json!([{"kind":"text","text":"check"},{"kind":"attachment","attachmentId":ID}])
    );
}
#[tokio::test]
async fn bad_second_file_or_too_many_files_prevents_any_stage() {
    let (t, b) = setup().await;
    let good = file("one.png", "image/png", 4);
    for (files, reason) in [
        (
            vec![good.clone(), file("text.txt", "text/plain", 4)],
            words::FILE_TYPE,
        ),
        (
            vec![good.clone(), file("big.png", "image/png", 15333336)],
            "is 11.5 MB. Claude takes up to 10.5 MB.",
        ),
        (
            vec![good.clone(), file("report.pdf", "application/pdf", 4)],
            "Claude can't take PDFs as attachments. Write the file's path in the prompt, and Claude reads it.",
        ),
        (vec![good; 33], words::TOO_MANY_FILES),
    ] {
        let response = send(&t, PATH, Some(json!({"text":"check","files":files}))).await;
        assert_eq!(response.status, 400);
        let value: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        assert!(value["message"].as_str().unwrap().contains(reason));
    }
    assert!(b.tools.lock().unwrap().is_empty());
    assert!(b.commands.lock().unwrap().is_empty());
}
#[tokio::test]
async fn cancelling_and_leaving_while_appending_retire_the_active_stage() {
    for leave in [false, true] {
        let (t, b) = setup().await;
        b.stall.store(true, Ordering::SeqCst);
        b.upload_replies.lock().unwrap().push_back(Some(stage(0)));
        let mut request = std::pin::pin!(send(
            &t,
            PATH,
            Some(json!({"text":"check","files":[file("one.png","image/png",4)]}))
        ));
        assert!(futures_util::poll!(&mut request).is_pending());
        assert!(t.file_line().unwrap().contains("Uploading"));
        if leave {
            t.show_home();
        } else {
            assert!(t.cancel_upload());
        }
        assert_ne!(request.await.status, 200);
        tokio::task::yield_now().await;
        assert!(
            matches!(b.tools.lock().unwrap().last(),Some(ClientTool::SessionAttachmentCancel{stage_id,..}) if stage_id==ID)
        );
        assert!(b.commands.lock().unwrap().is_empty());
    }
}
#[tokio::test]
async fn returned_files_are_session_scoped_expire_or_are_consumed_once() {
    use agentstudio_gateway_contract::session_command_wire::{
        SessionCommandOutcome, SessionCommandResult,
    };
    for expire in [false, true] {
        let (mut t, b) = setup().await;
        let clock = Arc::new(ManualLinkClock::new());
        t.clock = clock.clone();
        let target = t.lock().focused.clone().unwrap();
        t.remember_files(&target,&SessionCommandResult{command_id:ID.into(),outcome:SessionCommandOutcome::OnRecord{receipt:1},returned_text:None,router_reply:Some(json!({"ending":{"kind":"queueChanged","change":{"kind":"pulledBack","parts":[{"kind":"attachment","attachmentId":ID,"name":"one.png","mediaType":"image/png","bytes":3}]}}}))});
        assert!(t.file_line().unwrap().contains("one.png"));
        clock.advance(Duration::from_millis(599999));
        assert!(t.file_line().unwrap().contains("one.png"));
        if expire {
            clock.advance(Duration::from_millis(1));
            assert!(t.file_line().unwrap().contains("expired"));
            assert_ne!(
                send(&t, PATH, Some(json!({"text":"draft"}))).await.status,
                200
            );
            t.remove_files_for(&target);
        } else {
            assert_eq!(
                send(&t, PATH, Some(json!({"text":"draft"}))).await.status,
                200
            );
            assert_eq!(
                b.commands.lock().unwrap()[0].request["action"]["parts"][1]["attachmentId"],
                ID
            );
        }
        assert!(t.file_line().is_none());
        assert!(b.tools.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_refusal_after_the_first_file_never_submits_a_partial_prompt() {
    let mut peer = backend();
    let caps = peer.catalog.as_mut().unwrap();
    caps.agent_program =
        agentstudio_gateway_contract::session_commands_ext_wire::client::AgentProgram::Antigravity;
    caps.attachments.media_types.push("application/pdf".into());
    let (t, b) = setup_with_backend(peer);
    let t = t.with_attachment_digest(|_| "a".repeat(64));
    open(&t).await;
    let denied = json!({"kind":"refused"});
    b.upload_replies.lock().unwrap().extend([
        Some(stage(0)),
        Some(stage(4)),
        Some(stored(3)),
        Some(stage(0)),
        Some(stage(4)),
        Some(denied),
    ]);
    let response=send(&t,PATH,Some(json!({"text":"two","files":[file("one.png","image/png",4),file("two.pdf","application/pdf",4)]}))).await;
    assert_eq!(response.status, 400);
    let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert!(body["message"].as_str().unwrap().contains("two.pdf"));
    assert!(b.commands.lock().unwrap().is_empty());
}

#[tokio::test]
async fn already_expired_grant_never_becomes_sendable() {
    use agentstudio_gateway_contract::session_command_wire::{
        SessionCommandOutcome, SessionCommandResult,
    };
    let (t, b) = setup().await;
    let target = t.lock().focused.clone().unwrap();
    t.remember_files(&target,&SessionCommandResult{command_id:ID.into(),outcome:SessionCommandOutcome::OnRecord{receipt:1},returned_text:None,router_reply:Some(json!({"ending":{"kind":"queueChanged","change":{"kind":"pulledBack","parts":[{"kind":"attachment","attachmentId":ID,"name":"sample.png","mediaType":"image/png","bytes":3,"expiresAtMs":0}]}}}))});
    assert!(t.file_line().unwrap().contains("expired"));
    assert_eq!(
        send(&t, PATH, Some(json!({"text":"draft"}))).await.status,
        400
    );
    assert!(b.commands.lock().unwrap().is_empty());
    t.remove_files_for(&target);
    assert!(t.file_line().is_none());
}

#[tokio::test]
async fn upload_waits_for_the_composer_even_when_the_request_arrives_first() {
    for cancel in [true, false] {
        let (t, b) = setup().await;
        let ready = t.hold_for_draft("ses_demo".into());
        b.upload_replies.lock().unwrap().push_back(Some(
            json!({"kind":"command","response":{"kind":"refused"}}),
        ));
        let mut request = std::pin::pin!(send(
            &t,
            PATH,
            Some(json!({"text":"draft","files":[file("one.png","image/png",4)]}))
        ));
        assert!(futures_util::poll!(&mut request).is_pending());
        assert!(b.tools.lock().unwrap().is_empty());
        if cancel {
            assert!(t.cancel_upload());
        }
        ready.send_replace(true);
        let reply = request.await;
        assert_eq!(reply.status, 400);
        let value: serde_json::Value =
            serde_json::from_slice(&reply.bytes().await.unwrap()).unwrap();
        assert_eq!(value["message"] == UPLOAD_CANCELLED, cancel);
        assert_eq!(b.tools.lock().unwrap().len(), usize::from(!cancel));
        assert!(b.commands.lock().unwrap().is_empty());
    }
}

// Driven by the daemon e2e in the root workspace. Only the ClientTool
// boundary crosses the socket. The upload, retry and prompt are the client's.
#[cfg(unix)]
#[tokio::test]
#[ignore = "requires the daemon upload_resume e2e peer"]
async fn upload_over_link() {
    let socket =
        std::os::unix::net::UnixStream::connect(std::env::var_os("AGSTUI_UPLOAD_SOCKET").unwrap())
            .unwrap();
    let target: serde_json::Value =
        serde_json::from_str(&std::env::var("AGSTUI_UPLOAD_TARGET").unwrap()).unwrap();
    let id = target["sessionId"].as_str().unwrap();
    let mut gateway = backend();
    gateway.directory=Some(serde_json::from_value(json!({"sessions":[{"machineId":"m","title":"upload","sessionId":id,"endpoint":target["endpoint"]}]})).unwrap());
    *gateway.upload_socket.lock().unwrap() = Some(socket);
    let (t, b) = setup_with_backend(gateway);
    let t = t.with_attachment_digest(|_| "a".repeat(64));
    assert!(t.refresh_sessions().await && t.open_session(id).await);
    let response = send(
        &t,
        &format!("session/{id}/prompt"),
        Some(json!({"text":"check","files":[file("sample.png","image/png",49156)]})),
    )
    .await;
    assert_eq!(response.status, 200);
    let sent = b.commands.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].request["action"]["parts"],
        json!([{"kind":"text","text":"check"},{"kind":"attachment","attachmentId":ID}])
    );
}

#[tokio::test]
async fn invalid_prompt_never_stages_a_file() {
    let (t, b) = setup().await;
    for mut input in [
        json!({"text":"  "}),
        json!({"text":"go","skills":[{"id":"a"},{"id":"b"}]}),
        json!({"text":"go","name":"missing"}),
        json!({"text":"go","name":"review","skills":[{"id":"a"}]}),
    ] {
        input["files"] = json!([file("sample.png", "image/png", 4)]);
        assert_eq!(send(&t, PATH, Some(input)).await.status, 400);
    }
    assert!(b.tools.lock().unwrap().is_empty());
    assert!(b.commands.lock().unwrap().is_empty());
}
#[tokio::test]
async fn attachment_refusal_names_the_session_mac() {
    let mut gateway = backend();
    gateway.directory=Some(serde_json::from_value(json!({"partial":true,"sessions":[{"sessionId":"ses_demo","machineId":"m","machineLabel":"Garden","title":"Demo","endpoint":{"serviceId":"00000000-0000-0000-0000-000000000001","endpointId":"codex-local"}}]})).unwrap());
    let (t, b) = setup_with_backend(gateway);
    let t = t.with_attachment_digest(|_| "a".repeat(64));
    open(&t).await;
    b.upload_replies
        .lock()
        .unwrap()
        .push_back(Some(json!({"kind":"olderRouter"})));
    let reply = send(
        &t,
        PATH,
        Some(json!({"text":"go","files":[file("sample.png","image/png",4)]})),
    )
    .await;
    let body: serde_json::Value = serde_json::from_slice(&reply.bytes().await.unwrap()).unwrap();
    assert_eq!(
        body["message"],
        "The Router on Garden is older. Update it to use this."
    );
}

#[test]
fn attachment_notices_clean_and_bound_all_names() {
    let name = format!("bad\u{202e}\u{2066}{}.png", "a".repeat(180));
    let caps = backend().catalog.unwrap();
    assert_eq!(
        validate(&name, "image/webp", 12, &caps).unwrap_err(),
        "Claude can't take WebP files."
    );
    for (media, bytes) in [("image/foo", 1), ("image/png", u64::MAX)] {
        let line = validate(&name, media, bytes, &caps).unwrap_err();
        assert!(
            line.contains("bad")
                && !line.contains(['\u{202e}', '\u{2066}'])
                && line.chars().count() <= 90,
            "{line}"
        );
    }
}

#[test]
fn returned_file_line_preserves_the_count_and_the_remove_hint() {
    use crate::prompt_files::ReturnedFile;
    let line = |names: Vec<&str>| {
        ReturnedFiles {
            command: ID.into(),
            until: 1,
            files: names
                .iter()
                .map(|name| ReturnedFile {
                    attachment_id: ID.into(),
                    name: name.to_string(),
                    media_type: "image/png".into(),
                    bytes: 1,
                    expires_at_ms: None,
                })
                .collect(),
        }
        .line(0)
    };
    assert_eq!(
        line(vec!["a.png", "b.png", "c.png"]),
        "3 files: a.png, b.png and 1 more"
    );
    let name = format!("a\u{202e}\u{e0001}{}", "a".repeat(185));
    let all = line(vec![&name; 32]);
    assert!(all.starts_with("32 files: ") && all.ends_with(" and 30 more"));
    assert!(!all.contains(['\u{202e}', '\u{e0001}']) && all.chars().count() <= 90);
}

#[tokio::test]
async fn pdf_path_requires_a_matching_local_directory_entry() {
    let (transport, _) = setup().await;
    assert!(!transport.pdf_refusal("ses_demo").unwrap().local);
    assert!(transport.pdf_refusal("another").is_none());
    let mut peer = backend();
    peer.catalog
        .as_mut()
        .unwrap()
        .attachments
        .media_types
        .push("application/pdf".into());
    let (accepting, _) = setup_with_backend(peer);
    open(&accepting).await;
    assert!(accepting.pdf_refusal("ses_demo").is_none());
}

#[tokio::test]
async fn lost_piece_resumes_at_the_ack_then_replaces_a_retired_stage_once() {
    let (t, b) = setup().await;
    let retired = json!({"kind":"command","response":{"kind":"answered","address":{"machineId":ID,"sessionId":"ses_demo","attachmentGeneration":1},"requestId":ID,"ending":{"kind":"refused","reason":"stageRetired","next":"newRequestId"}}});
    serde_json::from_value::<StageResponse>(retired.clone()).unwrap();
    let size = 32768;
    b.upload_replies.lock().unwrap().extend([
        Some(stage(0)),
        None,
        Some(stage(16384)),
        Some(retired),
        Some(stage(0)),
        Some(stage(size)),
        Some(stored(24576)),
    ]);
    let result = send(
        &t,
        PATH,
        Some(json!({"text":"send","files":[file("test.png","image/png",size)]})),
    )
    .await;
    assert_eq!(result.status, 200);
    let tools = b.tools.lock().unwrap();
    assert!(matches!(tools.as_slice(),[
        ClientTool::SessionAttachmentBegin{request_id:a,..},
        ClientTool::SessionAttachmentAppend{offset:0,..},
        ClientTool::SessionAttachmentBegin{request_id:b,..},
        ClientTool::SessionAttachmentAppend{offset:16384,..},
        ClientTool::SessionAttachmentBegin{request_id:c,..},
        ClientTool::SessionAttachmentAppend{offset:0,..},
        ClientTool::SessionAttachmentFinalize{..}
    ] if a==b && a!=c));
}
