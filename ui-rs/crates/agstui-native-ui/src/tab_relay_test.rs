use super::{Arc, TabCalls, json, tab_response};
#[derive(Debug, PartialEq)]
pub(super) enum ForkAnswer {
    Created,
    Refused,
}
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
        let Ok(rpc) = serde_json::from_slice::<serde_json::Value>(&request[offset + 4..]) else {
            continue;
        };
        let mut rpc = rpc;
        let recovery = rpc["params"]["arguments"].get("page").cloned();
        if recovery.is_some() {
            assert_eq!(rpc["params"]["name"], "events_observe");
            rpc["params"]["arguments"] = rpc["params"]["arguments"]["observe"].take();
        }
        requests.remove(&id);
        for _ in 0..crate::shell_schedule::turns() {
            tokio::task::yield_now().await;
        }
        let (reply, paused) = {
            let mut calls = calls.lock().unwrap();
            if rpc["params"]["name"] == "session_list"
                && rpc["params"]["arguments"]["directoryRead"] == "membership"
            {
                assert!(rpc["params"]["arguments"].get("titleFilter").is_none());
                calls.renewal.membership_checks += 1;
            }
            let reply = if calls.central_down && rpc["params"]["name"] == "events_observe" {
                let error = json!({"mcpResult":"error","kind":"unavailable","message":"Central could not be reached"});
                let body=json!({"jsonrpc":"2.0","id":rpc["id"],"result":{"content":[{"type":"text","text":error.to_string()}],"structuredContent":error,"isError":true}}).to_string();
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
            } else if calls.refuse_archived_pages
                && calls.archived_first
                && rpc["params"]["name"] == "session_read_page"
                && rpc["params"]["arguments"]["target"]["sessionId"] == super::FIRST
            {
                calls.pages.push(super::FIRST.into());
                "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n".into()
            } else if calls.fork_history.is_some()
                && rpc["params"]["name"] == "session_read_page"
                && rpc["params"]["arguments"]["target"]["sessionId"] == super::FIRST
            {
                calls.pages.push(super::FIRST.into());
                let rows=["first own message","middle own message","last own message"].iter().enumerate().map(|(i,text)|json!({"items":[{"id":format!("original-{i}"),"order":(i+1).to_string(),"firstSeenAtMs":10,"body":{"kind":"user","body":{"kind":"message","sender":"reader","text":{"text":text,"cut":false}}}}]})).collect::<Vec<_>>();
                super::tab_json(
                    &rpc,
                    json!({"kind":"ok","target":rpc["params"]["arguments"]["target"],"page":{"asOf":{"kind":"savedHistory","historyId":"book","event":"3"},"pinId":"pin","messages":rows,"older":{"kind":"exhausted"},"newer":{"kind":"exhausted"}}}),
                )
            } else {
                let reply = if calls.renewal.running {
                    super::renewal_shell::running_reply(&rpc, &mut calls)
                        .unwrap_or_else(|| tab_response(&rpc, &mut calls))
                } else {
                    tab_response(&rpc, &mut calls)
                };
                let request = &rpc["params"]["arguments"]["request"];
                if calls.fork_history == Some(ForkAnswer::Refused)
                    && request["action"]["kind"] == "forkSession"
                {
                    super::tab_json(
                        &rpc,
                        json!({"commandId":request["requestId"],"outcome":{"kind":"onRecord","receipt":2},
                    "routerReply":{"kind":"answered","ending":{"kind":"refused","reason":"forkUnsupported"}}}),
                    )
                } else {
                    reply
                }
            };
            let reply = if let Some(page) = &recovery
                && reply.contains("text/event-stream")
            {
                let page_rpc =
                    json!({"id":rpc["id"],"params":{"name":"session_read_page","arguments":page}});
                let response = if calls.renewal.running {
                    super::renewal_shell::running_reply(&page_rpc, &mut calls).unwrap()
                } else {
                    tab_response(&page_rpc, &mut calls)
                };
                let wire: serde_json::Value =
                    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap();
                let data = wire["result"]["structuredContent"].to_string();
                let event = format!("event: recoveryEnd\ndata: {}\n\n", json!(data));
                let (head, body) = reply.split_once("\r\n\r\n").unwrap();
                format!("{head}\r\n\r\n{:x}\r\n{event}\r\n{body}", event.len())
            } else {
                reply
            };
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
                Some("session_read_page" | "events_observe")
                    if calls.reopened
                        && (recovery.is_some() || rpc["params"]["name"] == "session_read_page") =>
                {
                    calls.hold_reopen_page.take()
                }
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
        if let Some(stream) = follow
            && let Some(live) = calls.lock().unwrap().account_script.event.take()
        {
            let event = format!("event: item\ndata: {live}\n\n");
            let chunk = format!("{:x}\r\n{event}\r\n", event.len());
            frame.extend(stream.to_le_bytes());
            frame.push(2);
            frame.extend(u32::try_from(chunk.len()).unwrap().to_le_bytes());
            frame.extend(chunk.as_bytes());
        }
        let update = {
            let mut peer = calls.lock().unwrap();
            if follow.is_some()
                && let Some(reason) = peer.renewal.end.take()
            {
                if std::mem::take(&mut peer.renewal.refuse_next) {
                    peer.renewal.end = Some(reason);
                }
                follow.take().map(|id| (id, Some(reason)))
            } else if peer.closed {
                follow.take().map(|id| (id, Some("closed")))
            } else if peer.answer_due && follow.is_some() {
                peer.answer_due = false;
                follow.map(|id| (id, None))
            } else {
                None
            }
        };
        if let Some((stream, closing)) = update {
            let event = if let Some(reason) = closing {
                format!("event: ended\ndata: {{\"reason\":\"{reason}\"}}\n\n")
            } else {
                let item = json!({"id":"a2","order":"2","firstSeenAtMs":20,"body":{"kind":"assistant","group":{"id":"g2","order":"2"},"body":{"kind":"message","text":{"text":"Answer after reopen","cut":false}}}});
                let live = json!({"phase":"live","cursor":{"epoch":"9","sequence":"2"},"record":{"sequence":2,"event":{"kind":"sessionItem","item":item}}});
                format!("event: item\ndata: {live}\n\n")
            };
            let mut chunk = format!("{:x}\r\n{event}\r\n", event.len());
            if closing.is_some() {
                chunk.push_str("0\r\n\r\n");
            }
            frame.extend(stream.to_le_bytes());
            frame.push(2);
            frame.extend(u32::try_from(chunk.len()).unwrap().to_le_bytes());
            frame.extend(chunk.as_bytes());
            if closing.is_some() {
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
