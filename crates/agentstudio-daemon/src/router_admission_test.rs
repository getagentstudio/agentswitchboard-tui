//! A Router that closes each HTTP response and silently drops excess connections.
use super::*;
use crate::{
    router_read_bridge::RouterReadBridge, session_workspace_directory::FixedSessionWorkspaces,
};
use agentstudio_link_core::{LinkClock, LinkInstant, LinkSleep};
use agentstudio_test_support::ManualLinkClock;
use serde_json::json;
use std::{
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};

struct TestClock {
    time: ManualLinkClock,
    waiting: mpsc::UnboundedSender<LinkInstant>,
}
impl LinkClock for TestClock {
    fn now(&self) -> LinkInstant {
        self.time.now()
    }
    fn now_unix_ms(&self) -> u64 {
        self.time.now_unix_ms()
    }
    fn sleep_until(&self, deadline: LinkInstant) -> LinkSleep {
        self.waiting.send(deadline).unwrap();
        self.time.sleep_until(deadline)
    }
}
#[derive(Default)]
struct Counts {
    accepted: AtomicUsize,
    dropped: AtomicUsize,
    calls: Mutex<Vec<String>>,
}
async fn limited_peer(
    listener: TcpListener,
    clock: ManualLinkClock,
    counts: Arc<Counts>,
    mut restart: mpsc::UnboundedReceiver<oneshot::Sender<()>>,
    updates: tokio::sync::broadcast::Sender<usize>,
) {
    let mut connections = tokio::task::JoinSet::new();
    let mut balance = 4000u64;
    let mut last = clock.now_unix_ms();
    let slots = Arc::new(tokio::sync::Semaphore::new(32));
    loop {
        let stream = tokio::select! {
            Some(ready)=restart.recv()=>{
                connections.shutdown().await;
                balance=4000;
                ready.send(()).unwrap();
                continue;
            }
            Some(_)=connections.join_next()=>continue,
            result=listener.accept()=>result.unwrap().0
        };
        let now = clock.now_unix_ms();
        balance = (balance + now - last).min(4000);
        last = now;
        let slot = slots.clone().try_acquire_owned();
        if balance < 125 || slot.is_err() {
            counts.dropped.fetch_add(1, SeqCst);
            continue;
        }
        balance -= 125;
        counts.accepted.fetch_add(1, SeqCst);
        let seen = counts.clone();
        let updates = updates.clone();
        connections.spawn(async move {
            let _slot=slot.unwrap();
            let service=service_fn(move |req:Request<Incoming>|{
                let seen=seen.clone();
                let updates=updates.clone();
                async move{
                    let data=req.into_body().collect().await.unwrap().to_bytes();
                    let body:serde_json::Value=serde_json::from_slice(&data).unwrap();
                    let name=body["params"]["name"].as_str().unwrap_or("list");
                    seen.calls.lock().unwrap().push(name.into());
                    let follow=name==RouterReadTool::Follow.name();
                    let response:StubBody=if follow{
                        let feed=futures_util::stream::unfold(updates.subscribe(),|mut rx|async move{
                            let order=rx.recv().await.ok()?;
                            let message=json!({"jsonrpc":"2.0","method":FOLLOW_FRAME_NOTIFICATION,"params":{"frame":{"kind":"event","ordinal":order.to_string()}}});
                            let event=Frame::data(Bytes::from(format!("data: {message}\n\n")));
                            Some((Ok::<_,Infallible>(event),rx))
                        });
                        BodyExt::boxed(StreamBody::new(feed))
                    } else {
                        let value=json!({"result":{"tools":[{"name":"session_capabilities"}],"structuredContent":{"kind":"ok"}}});
                        Full::new(Bytes::from(value.to_string())).boxed()
                    };
                    Ok::<_,Infallible>(Response::builder().header("connection","close").header("content-type",if follow{"text/event-stream"}else{"application/json"}).body(response).unwrap())
                }
            });
            let _=http1::Builder::new().serve_connection(TokioIo::new(stream),service).await;
        });
    }
}

async fn eight_chats(size: usize) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let time = ManualLinkClock::new();
    let (waiting, mut waits) = mpsc::unbounded_channel();
    let clock = Arc::new(TestClock {
        time: time.clone(),
        waiting,
    });
    let client = RouterReadBridge::new(
        tokio::runtime::Handle::current(),
        RouterHttpClient::new(listener.local_addr().unwrap()),
        "machine".into(),
        Arc::new(FixedSessionWorkspaces::default()),
        Arc::new(OnceLock::new()),
        clock,
    )
    .client;
    let counts = Arc::new(Counts::default());
    let (restart, control) = mpsc::unbounded_channel();
    let (updates, _) = tokio::sync::broadcast::channel(64);
    let peer = tokio::spawn(limited_peer(
        listener,
        time.clone(),
        counts.clone(),
        control,
        updates.clone(),
    ));
    let args = json!({"readVersion":2});
    let auth = credential();
    let id = reader();
    let mut follows = Vec::new();
    for chat in 0..8 {
        let args = json!({"readVersion":2,"session":chat});
        let FollowReply::Stream(stream) = client.follow(&args, &auth, &id).await.unwrap() else {
            panic!()
        };
        follows.push(stream);
    }
    let before = counts.accepted.load(SeqCst);
    let mut acted = false;
    let advance = |deadline: LinkInstant| {
        time.advance(Duration::from_millis(
            deadline.as_millis().saturating_sub(time.now_unix_ms()),
        ));
    };
    let pieces = (size.div_ceil(3) * 4).div_ceil(16384);
    let work = async {
        if size == 0 {
            let (ready, done) = oneshot::channel();
            restart.send(ready).unwrap();
            done.await.unwrap();
            for mut stream in follows.drain(..) {
                assert!(!matches!(stream.next_event().await, Ok(Some(_))));
            }
            for chat in 0..8 {
                let args = json!({"readVersion":2,"session":chat});
                let FollowReply::Stream(stream) = client.follow(&args, &auth, &id).await.unwrap()
                else {
                    panic!()
                };
                follows.push(stream);
                for tool in [
                    RouterReadTool::Page,
                    RouterReadTool::WaitingApprovals,
                    RouterReadTool::Capabilities,
                    RouterReadTool::Inspect,
                ] {
                    client.call(tool, &args, &auth, &id).await.unwrap();
                }
            }
        } else {
            client
                .call_command(RouterCommandTool::StageBegin, &args, &auth, &id)
                .await
                .unwrap();
            for piece in 0..pieces {
                if piece % 16 == 0 {
                    assert_eq!(updates.send(piece).unwrap(), 8);
                    let Some(FollowStreamEvent::Frame(frame)) =
                        follows[0].next_event().await.unwrap()
                    else {
                        panic!()
                    };
                    assert_eq!(
                        serde_json::from_str::<serde_json::Value>(frame.get()).unwrap()["ordinal"],
                        piece.to_string()
                    );
                    client
                        .call(
                            RouterReadTool::Page,
                            &json!({"session":piece/16%8}),
                            &auth,
                            &id,
                        )
                        .await
                        .unwrap();
                }
                client
                    .call_command(
                        RouterCommandTool::StageAppend,
                        &json!({"offset":piece*16384,"piece":"a".repeat((size.div_ceil(3)*4-piece*16384).min(16384))}),
                        &auth,
                        &id,
                    )
                    .await
                    .unwrap();
            }
            client
                .call_command(RouterCommandTool::StageFinalize, &args, &auth, &id)
                .await
                .unwrap();
        }
    };
    tokio::pin!(work);
    loop {
        tokio::select! {
            ()=&mut work=>break,
            Some(deadline)=waits.recv()=>{
                if size!=0 && !acted {
                    let start=time.now();
                    for kind in ["autoPrompt","interruptTurn"] {
                        client.call_command(RouterCommandTool::Submit,&json!({"action":{"kind":kind}}),&auth,&id).await.unwrap();
                    }
                    assert_eq!(start,time.now());
                    acted=true;
                }
                advance(deadline);
            }
        }
    }
    assert_eq!(counts.dropped.load(SeqCst), 0);
    let total = counts.accepted.load(SeqCst);
    assert_eq!(before, 9);
    if size == 0 {
        assert_eq!(total - before, 41);
    } else {
        assert!(acted);
        assert_eq!(total - before, pieces + pieces.div_ceil(16) + 4);
        assert!(time.now_unix_ms() < 125000);
    }
    eprintln!(
        "bytes={size} connections={total} dropped=0 elapsed={}ms",
        time.now_unix_ms()
    );
    peer.abort();
}
#[tokio::test]
async fn upload_300_kb() {
    eight_chats(300_000).await;
}
#[tokio::test]
async fn upload_screenshot() {
    eight_chats(4_254_578).await;
}
#[tokio::test]
async fn upload_ten_mib() {
    eight_chats(10 * 1024 * 1024).await;
}
#[tokio::test]
async fn restart_with_eight_chats() {
    eight_chats(0).await;
}

#[tokio::test]
async fn gate_keeps_twelve_for_interaction_and_retires_cancelled_waiters() {
    use super::super::router_admission::{Priority::*, RouterAdmission};
    use futures_util::poll;
    let time = Arc::new(ManualLinkClock::new());
    let gate = Arc::new(RouterAdmission::new(time.clone()));
    let mut places = Vec::new();
    for _ in 0..20 {
        places.push(gate.enter(Upload).await);
    }
    let mut upload = std::pin::pin!(gate.enter(Upload));
    assert!(poll!(&mut upload).is_pending());
    for _ in 0..12 {
        places.push(gate.enter(Front).await);
    }
    let mut background = std::pin::pin!(gate.enter(Background));
    let mut front = std::pin::pin!(gate.enter(Front));
    let mut cancelled = Box::pin(gate.enter(Person));
    let mut first = std::pin::pin!(gate.enter(Person));
    let mut second = std::pin::pin!(gate.enter(Person));
    assert!(poll!(&mut background).is_pending());
    assert!(poll!(&mut front).is_pending());
    assert!(poll!(&mut cancelled).is_pending());
    assert!(poll!(&mut first).is_pending());
    assert!(poll!(&mut second).is_pending());
    time.advance(Duration::from_secs(4));
    assert!(
        poll!(&mut cancelled).is_pending(),
        "follow slots still occupied"
    );
    drop(cancelled);
    places.pop();
    assert!(poll!(&mut second).is_pending());
    assert!(poll!(&mut front).is_pending());
    assert!(poll!(&mut background).is_pending());
    assert!(poll!(&mut upload).is_pending());
    drop(first.await);
    drop(second.await);
    drop(front.await);
    drop(background.await);
    drop(upload.await);
}
