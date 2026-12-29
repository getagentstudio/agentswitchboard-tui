//! The UI workspace's signed upload peer sends ClientTool requests over
//! a private socket to the live gateway source, QUIC daemon and HTTP Router.
use crate::{
    fake_session_router::RouterFaults,
    live_link_scene::{FORTY, LiveLinkScene, OUTCOME_LIMIT, SceneClock, target},
};
use agentstudio_gateway::session::session_source::SessionSource;
use agentstudio_gateway_contract::session_commands_ext_wire::ClientTool;
use agentstudio_link_quiche::LinkClock;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

const STAGE: &str = "01938a3e-7c2d-7a11-8b22-334455667741";
const BYTES: usize = 49156;
#[derive(Clone, Copy, Debug)]
pub enum AppendLoss {
    BeforeStore,
    AfterStore,
}
#[derive(Default, Clone, Debug)]
pub struct UploadTrace {
    requests: Vec<String>,
    received: usize,
    offsets: Vec<usize>,
    finalized: usize,
}
impl UploadTrace {
    pub fn answer(&mut self, tool: &str, args: &Value, loss: Option<AppendLoss>) -> Option<Value> {
        let mut lost = false;
        match tool {
            "session_command_stage_begin" => {
                assert_eq!(args["verb"]["kind"], "attachment");
                assert_eq!(args["encodedLen"], BYTES);
                self.requests.push(args["requestId"].as_str()?.into());
            }
            "session_command_stage_append" => {
                assert_eq!(args["stageId"], STAGE);
                let offset = usize::try_from(args["offset"].as_u64()?).ok()?;
                assert_eq!(offset, self.received);
                self.offsets.push(offset);
                lost = self.offsets.len() == 2 && loss.is_some();
                if lost && matches!(loss, Some(AppendLoss::BeforeStore)) {
                    return None;
                }
                let piece = args["piece"].as_str()?;
                assert!(piece.bytes().all(|b| b == b'A'));
                self.received += piece.len();
            }
            "session_command_stage_finalize" => {
                assert_eq!(args["stageId"], STAGE);
                assert_eq!(self.received, BYTES);
                self.finalized += 1;
                return Some(
                    json!({"kind":"attachmentStored","attachmentId":STAGE,"bytes":BYTES*3/4,"expiresAtMs":2000000000000_u64}),
                );
            }
            _ => panic!("unexpected upload tool"),
        }
        (!lost).then(||json!({"kind":"staging","stageId":STAGE,"address":args["address"],"receivedBytes":self.received,"expiresAtMs":2000000000000_u64}))
    }
}

async fn scene(
    loss: AppendLoss,
) -> (
    LiveLinkScene,
    agentstudio_gateway::remote::link_session_source::LinkSessionSource,
) {
    let mut scene = LiveLinkScene::start(
        RouterFaults {
            append_loss: Some(loss),
            ..Default::default()
        },
        SceneClock::Manual,
    )
    .await;
    let source = scene
        .link_source()
        .with_command_driving(scene.clock.clone(), None);
    scene.connect().await;
    (scene, source)
}
fn verify(scene: &LiveLinkScene, loss: AppendLoss) {
    let trace = scene.router.snapshot().upload;
    assert_eq!(trace.requests.len(), 2);
    assert_eq!(trace.requests[0], trace.requests[1]);
    assert_eq!(trace.finalized, 1);
    let expected = match loss {
        AppendLoss::BeforeStore => vec![0, 16384, 16384, 32768, 49152],
        AppendLoss::AfterStore => vec![0, 16384, 32768, 49152],
    };
    assert_eq!(trace.offsets, expected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repeated_begin_restores_the_acknowledged_offset_across_a_link_replacement() {
    use ClientTool::*;
    for loss in [AppendLoss::BeforeStore, AppendLoss::AfterStore] {
        let (mut scene, source) = scene(loss).await;
        let target = target(FORTY);
        let begin = SessionAttachmentBegin {
            target: target.clone(),
            request_id: STAGE.into(),
            expires_at_ms: 2000000000000,
            encoded_len: BYTES as u64,
            sha256_hex: "a".repeat(64),
            media_type: "image/png".into(),
            name: "sample.png".into(),
        };
        let append = |offset: usize| SessionAttachmentAppend {
            target: target.clone(),
            stage_id: STAGE.into(),
            offset: offset as u64,
            piece: "A".repeat(BYTES - offset),
        };
        let send = |tool| source.client_tool(tool, CancellationToken::new());
        assert_eq!(send(begin.clone()).await.unwrap()["receivedBytes"], 0);
        assert!(send(append(0)).await.is_err());
        scene.cut_link().await;
        scene.connect().await;
        let offset = usize::try_from(
            send(begin).await.unwrap()["receivedBytes"]
                .as_u64()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(send(append(offset)).await.unwrap()["receivedBytes"], BYTES);
        let saved = send(SessionAttachmentFinalize {
            target,
            stage_id: STAGE.into(),
        })
        .await
        .unwrap();
        assert_eq!(saved["attachmentId"], STAGE);
        verify(&scene, loss);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the signed UI workspace transport test binary"]
async fn client_upload_recovers_before_and_after_storage_with_and_without_reconnection() {
    let client = std::env::var_os("AGSTUI_UPLOAD_CLIENT").unwrap();
    for loss in [AppendLoss::BeforeStore, AppendLoss::AfterStore] {
        for reconnect in [false, true] {
            let (mut scene, source) = scene(loss).await;
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("upload");
            let listener = tokio::net::UnixListener::bind(&socket).unwrap();
            let mut child = std::process::Command::new(&client)
                .args([
                    "--exact",
                    "--ignored",
                    "attachment_upload::tests::upload_over_link",
                ])
                .env("AGSTUI_UPLOAD_SOCKET", &socket)
                .env(
                    "AGSTUI_UPLOAD_TARGET",
                    serde_json::to_string(&target(FORTY)).unwrap(),
                )
                .spawn()
                .unwrap();
            let guard = scene.guard;
            let relay = async {
                let (stream, _) = listener.accept().await.unwrap();
                let (read, mut write) = stream.into_split();
                let mut lines = BufReader::new(read).lines();
                while let Some(line) = lines.next_line().await.unwrap() {
                    let tool: ClientTool = serde_json::from_str(&line).unwrap();
                    let result = source.client_tool(tool, CancellationToken::new()).await;
                    if result.is_err() && reconnect {
                        scene.cut_link().await;
                        scene.connect().await;
                    }
                    let reply = serde_json::to_string(&result.ok()).unwrap() + "\n";
                    write.write_all(reply.as_bytes()).await.unwrap();
                }
            };
            tokio::select! {
                ()=relay=>{},
                ()=guard.sleep_until(guard.now().after(OUTCOME_LIMIT))=>{
                    let _=child.kill();
                    let _=child.wait();
                    panic!("upload did not complete");
                }
            }
            assert!(child.wait().unwrap().success());
            verify(&scene, loss);
        }
    }
}
