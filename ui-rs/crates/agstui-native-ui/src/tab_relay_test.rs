use super::{Arc, TabCalls, json, tab_response};
pub(super) async fn serve_tabs(
    mut relay: tokio::io::DuplexStream,
    calls: Arc<std::sync::Mutex<TabCalls>>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut follow = None;
    let mut late_directory = None;
    let mut requests = std::collections::HashMap::<u32, Vec<u8>>::new();
    while let Ok(id) = relay.read_u32_le().await {
        let op = relay.read_u8().await.unwrap();
        let mut chunk = vec![0; usize::try_from(relay.read_u32_le().await.unwrap()).unwrap()];
        relay.read_exact(&mut chunk).await.unwrap();
        if op != 2 {
            continue;
        }
        let request = requests.entry(id).or_default();
        request.extend(chunk);
        let Some(offset) = request.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let Ok(rpc) = serde_json::from_slice(&request[offset + 4..]) else {
            continue;
        };
        requests.remove(&id);
        for _ in 0..crate::shell_schedule::turns() {
            tokio::task::yield_now().await;
        }
        let (reply, paused) = {
            let mut calls = calls.lock().unwrap();
            let reply = tab_response(&rpc, &mut calls);
            let paused = match rpc["params"]["name"].as_str() {
                Some("session_command_submit")
                    if calls.actions.last().is_some_and(|a| {
                        matches!(a["kind"].as_str(), Some("forkSession" | "reopenSession"))
                    }) =>
                {
                    calls.hold_fork.take()
                }
                Some("session_create") => calls.hold_create.take(),
                Some("session_start_options") => calls.hold_options.take(),
                Some("session_focus") => calls.hold_focus.take(),
                Some("session_read_page") if calls.reopened => calls.hold_reopen_page.take(),
                _ => None,
            };
            (reply, paused)
        };
        if let Some((started, resume)) = paused {
            let _ = started.send(());
            let _ = resume.await;
        }
        let mut frame = Vec::new();
        // Match the launcher's maximum relay payload, including large session lists.
        for chunk in reply
            .as_bytes()
            .chunks(agstui_opencode_transport::MAX_CHUNK_BYTES)
        {
            frame.extend(id.to_le_bytes());
            frame.push(2);
            frame.extend(u32::try_from(chunk.len()).unwrap().to_le_bytes());
            frame.extend(chunk);
        }
        if !reply.contains("text/event-stream") {
            frame.extend(id.to_le_bytes());
            frame.extend([3, 0, 0, 0, 0]);
        }
        if reply.contains("text/event-stream") {
            follow = Some(id);
        }
        if let Some(outage) = calls.lock().unwrap().outage.as_mut() {
            if outage.hold_list {
                outage.hold_list = false;
                late_directory = Some(frame);
                continue;
            }
            if rpc["params"]["name"] == "session_command_submit"
                && let Some(late) = late_directory.take()
            {
                frame.extend(late);
            }
        }
        let update = {
            let mut peer = calls.lock().unwrap();
            if peer.closed {
                follow.take().map(|id| (id, true))
            } else if peer.answer_due && follow.is_some() {
                peer.answer_due = false;
                follow.map(|id| (id, false))
            } else {
                None
            }
        };
        if let Some((stream, closing)) = update {
            let event = if closing {
                "event: ended\ndata: {\"reason\":\"closed\"}\n\n".into()
            } else {
                let item = json!({"id":"a2","order":"2","firstSeenAtMs":20,"body":{"kind":"assistant","group":{"id":"g2","order":"2"},"body":{"kind":"message","text":{"text":"Answer after reopen","cut":false}}}});
                let live = json!({"phase":"live","cursor":{"epoch":"9","sequence":"2"},"record":{"sequence":2,"event":{"kind":"sessionItem","item":item}}});
                format!("event: item\ndata: {live}\n\n")
            };
            let mut chunk = format!("{:x}\r\n{event}\r\n", event.len());
            if closing {
                chunk.push_str("0\r\n\r\n");
            }
            frame.extend(stream.to_le_bytes());
            frame.push(2);
            frame.extend(u32::try_from(chunk.len()).unwrap().to_le_bytes());
            frame.extend(chunk.as_bytes());
            if closing {
                frame.extend(stream.to_le_bytes());
                frame.extend([3, 0, 0, 0, 0]);
            }
        }
        for _ in 0..crate::shell_schedule::turns() {
            tokio::task::yield_now().await;
        }
        if relay.write_all(&frame).await.is_err() {
            break;
        }
    }
}
