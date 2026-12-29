//! A Router model owns the accepted length independently of daemon bookkeeping.
//! Requests cross the actual HTTP bridge. Only the peer chooses which reply arrives.
use super::*;
use agentstudio_link_wire::wire_limits::STAGE_PIECE_MAX_BYTES as PIECE_BYTES;
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::generators as gs;
use tokio::sync::oneshot;

type Answer = oneshot::Sender<StubAnswer>;

struct Upload {
    host: Harness,
    router: StubRouter,
    replies: mpsc::UnboundedReceiver<Answer>,
    link: LinkSerial,
    request: u64,
    stored: u32,
}

impl Upload {
    async fn open() -> Self {
        let (tx, replies) = mpsc::unbounded_channel();
        let router = stub_router(StubAnswer::Controlled(tx)).await;
        Self {
            host: harness(router.address),
            router,
            replies,
            link: LINK,
            request: 10,
            stored: 0,
        }
    }

    fn command(&mut self) -> CommandKey {
        self.request += 1;
        CommandKey {
            link: self.link,
            ..key(self.request)
        }
    }

    fn offset(&self) -> u64 {
        u64::from(self.stored) * PIECE_BYTES as u64
    }

    fn staging(&self) -> String {
        serde_json::json!({"kind":"staging","stageId":"stage-1","receivedBytes":self.offset()})
            .to_string()
    }

    async fn begin(&mut self) -> (CommandKey, Answer) {
        let id = self.command();
        let start = call(
            CommandCallKind::StageBegin,
            r#"{"verb":{"kind":"attachment"}}"#,
        );
        assert_eq!(
            self.host
                .bridge
                .call_command_on(id, &start, Some(&ticket())),
            CommandAnswer::Later
        );
        let wire = self.router.seen.recv().await.unwrap();
        assert_eq!(wire.body["params"]["name"], "session_command_stage_begin");
        (id, self.replies.recv().await.unwrap())
    }

    async fn answer(&mut self, (id, reply): (CommandKey, Answer), value: String) {
        reply.send(StubAnswer::Content(value.clone())).unwrap();
        assert_eq!(self.host.next_answer().await, (id, answered(&value)));
    }

    async fn resume(&mut self) {
        let call = self.begin().await;
        self.answer(call, self.staging()).await;
    }

    async fn append(&mut self) -> (CommandKey, Answer) {
        let id = self.command();
        let data = vec![b'a'; PIECE_BYTES];
        assert_eq!(
            self.host
                .bridge
                .append_stage_piece_on(id, &piece(self.stored, &data), Some(&ticket())),
            CommandAnswer::Later
        );
        let wire = self.router.seen.recv().await.unwrap();
        let args = &wire.body["params"]["arguments"];
        assert_eq!(wire.body["params"]["name"], "session_command_stage_append");
        assert_eq!(args["offset"], self.offset());
        assert_eq!(args["piece"].as_str().unwrap().len(), PIECE_BYTES);
        (id, self.replies.recv().await.unwrap())
    }

    fn check_position(&self) {
        let guard = self.host.bridge.commands.progress.lock().unwrap();
        let cursor = guard.cursors.get(&(self.link, "stage-1".into())).unwrap();
        assert_eq!(
            (cursor.next_seq, cursor.next_offset),
            (self.stored, self.offset())
        );
    }

    async fn step(&mut self, action: usize) {
        match action {
            0 => self.resume().await,
            1 => {
                let call = self.append().await;
                self.stored += 1;
                self.answer(call, self.staging()).await;
            }
            2 | 3 => {
                let (id, reply) = self.append().await;
                if action == 3 {
                    self.stored += 1;
                }
                reply.send(StubAnswer::Status(503)).unwrap();
                assert_eq!(
                    self.host.next_answer().await,
                    (id, CommandWireOutcome::Unavailable)
                );
                self.resume().await;
            }
            4 | 8 => {
                let old = self.begin().await;
                let snapshot = self.staging();
                self.resume().await;
                if action == 4 {
                    let taken = self.append().await;
                    self.stored += 1;
                    self.answer(taken, self.staging()).await;
                }
                let live = self.append().await;
                self.answer(old, snapshot).await;
                self.check_position();
                let duplicate = self.command();
                assert_eq!(
                    self.host.bridge.append_stage_piece_on(
                        duplicate,
                        &piece(self.stored, b"x"),
                        Some(&ticket())
                    ),
                    refused(CommandRefusalReason::BadRequest)
                );
                self.stored += 1;
                self.answer(live, self.staging()).await;
            }
            5 | 6 => {
                let (id, reply) = self.append().await;
                reply.send(StubAnswer::Hold).unwrap();
                let task = self.host.bridge.commands.tasks[&id].clone();
                if action == 6 {
                    self.stored += 1;
                }
                let (begin, answer) = self.begin().await;
                let staging = self.staging();
                answer.send(StubAnswer::Content(staging.clone())).unwrap();
                assert_eq!(
                    self.host.next_answer().await,
                    (id, CommandWireOutcome::Unavailable)
                );
                assert_eq!(self.host.next_answer().await, (begin, answered(&staging)));
                assert!(
                    task.is_finished(),
                    "the slow append still owns its HTTP connection"
                );
                let next = self.append().await;
                self.stored += 1;
                self.answer(next, self.staging()).await;
            }
            7 => {
                let (_, reply) = self.append().await;
                reply.send(StubAnswer::Hold).unwrap();
                self.host.bridge.connection_closed_on(self.link);
                self.link = LinkSerial(self.link.0 + 1);
                self.resume().await;
            }
            _ => panic!("unknown generated upload action {action}"),
        }
        self.check_position();
    }
}

#[tokio::test]
async fn late_begin_preserves_the_next_piece() {
    let mut upload = Upload::open().await;
    upload.resume().await;
    upload.step(4).await;
}
#[tokio::test]
async fn repeated_begin_ends_slow_http_append() {
    let mut upload = Upload::open().await;
    upload.resume().await;
    upload.step(5).await;
}

#[tokio::test]
async fn closing_a_stage_answers_the_displaced_append_too() {
    for kind in [CommandCallKind::StageCancel, CommandCallKind::StageFinalize] {
        let mut upload = Upload::open().await;
        upload.resume().await;
        let (old, reply) = upload.append().await;
        reply.send(StubAnswer::Hold).unwrap();
        let close = upload.command();
        let request = call(kind, r#"{"stageId":"stage-1"}"#);
        assert_eq!(
            upload
                .host
                .bridge
                .call_command_on(close, &request, Some(&ticket())),
            CommandAnswer::Later
        );
        let _ = upload.router.seen.recv().await.unwrap();
        let answer = upload.replies.recv().await.unwrap();
        answer.send(StubAnswer::Content("{}".into())).unwrap();
        let mut pair = [
            upload.host.next_answer().await,
            upload.host.next_answer().await,
        ];
        pair.sort_by_key(|(id, _)| id.request.0);
        assert_eq!(
            pair,
            [
                (old, CommandWireOutcome::Unavailable),
                (close, answered("{}"))
            ]
        );
    }
}

#[test]
fn generated_upload_histories_follow_router_offsets() {
    const LABELS: [&str; 9] = [
        "begin",
        "append",
        "lost before store",
        "lost after store",
        "late begin",
        "repeat before store",
        "repeat after store",
        "new link",
        "late at equal offset",
    ];
    let mut reach = ReachTracker::new(&LABELS);
    let mut counts = [0usize; LABELS.len()];
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    hegel::Hegel::new(|tc| {
        let actions: [usize; 8] =
            std::array::from_fn(|_| usize::from(tc.draw(gs::integers::<u8>().max_value(8))));
        runtime.block_on(async {
            let mut upload = Upload::open().await;
            upload.resume().await;
            for index in actions {
                upload.step(index).await;
                counts[index] += 1;
                reach.mark(LABELS[index]);
            }
        });
    })
    .settings(campaign_settings("daemon upload histories", 48))
    .run();
    println!("upload histories {reach:?}");
    assert!(counts.iter().all(|&n| n >= 5), "{counts:?}");
    reach.assert_all_reached();
}
