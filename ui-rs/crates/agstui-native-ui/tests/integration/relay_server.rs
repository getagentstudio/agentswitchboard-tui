use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::net::UnixStream,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
pub const WORKSPACE: &str = "00000000-0000-7000-8000-000000000123";
pub const SESSION: &str = "00000000-0000-7000-8000-000000000222";

pub(super) struct PromptSeen(pub usize);

/// A ready frame may precede the write. Only the peer advances this count.
pub(super) fn prompt_count(app: &opentui::app::App) -> std::rc::Rc<std::cell::Cell<usize>> {
    let count = std::rc::Rc::new(std::cell::Cell::new(0));
    let receipt = count.clone();
    app.on_message(move |cx, seen: &PromptSeen| {
        receipt.set(seen.0);
        cx.app().request_redraw();
    });
    count
}

pub trait Script {
    fn reply(&mut self, name: &str, args: &Value) -> Option<Value>;
    fn take_hold(&mut self) -> bool;
    fn baseline(&self) -> Option<Value> {
        None
    }
    fn watch_opened(&mut self, _id: u32, _relay: &UnixStream) {}
    fn queued(&self) -> bool {
        false
    }
}

fn response(
    request: &[u8],
    error: bool,
    decided_elsewhere: &mut bool,
    starts: Option<&mut Vec<String>>,
    catalog: &mut Option<&mut dyn Script>,
) -> String {
    let wire = std::str::from_utf8(request).unwrap();
    assert!(wire.starts_with("POST /mcp HTTP/1.1"));
    let rpc: Value = serde_json::from_str(wire.split_once("\r\n\r\n").unwrap().1).unwrap();
    let original = &rpc["params"]["arguments"];
    let args = original.get("observe").unwrap_or(original);
    let name = rpc["params"]["name"].as_str().unwrap();
    let endpoint =
        json!({"endpointId":"codex-local","serviceId":"00000000-0000-0000-0000-000000000001"});
    let scripted = catalog
        .as_deref_mut()
        .and_then(|case| case.reply(name, args));
    let result = if let Some(value) = scripted {
        value
    } else {
        match name {
            "session_list" if starts.is_some() => {
                assert!(args.get("workspaceId").is_none());
                json!({"sessions":[],"machines":[{"machineId":SESSION,"thisMac":false,"reachable":true,"endpoints":[endpoint]}],
              "workspaces":[{"workspaceId":WORKSPACE},{"workspaceId":"00000000-0000-7000-8000-000000000124","name":"Garden"}]})
            }
            "session_start_options" if starts.is_some() => {
                assert_eq!(args["workspaceId"], WORKSPACE);
                json!({"agents":[{"agentProgram":"claude","endpoint":endpoint,"modes":[],"models":[],"catalogue":"none"}],"folders":["/demo"],"foldersTruncated":false})
            }
            "session_create" if starts.is_some() => {
                assert_eq!(args["workspaceId"], WORKSPACE);
                assert_eq!(args["workingDirectory"], "/demo");
                assert_eq!(args["mode"], "auto");
                assert!(args["model"].is_null());
                let starts = starts.unwrap();
                starts.push(args["operationId"].as_str().unwrap().to_owned());
                if starts.len() == 1 {
                    json!({"status":"notKnown"})
                } else {
                    json!({"status":"refused","reason":"creatorNotAllowed","detail":"Refused"})
                }
            }
            "session_capabilities" => json!({
                "agentProgram":"codex", "state":"loaded","current":{},
                "models":[], "modes":[], "skills":[], "commands":[],
                "attachments":{"mediaTypes":[],"maxBytes":0,"maxCount":32,"measured":false},
                "can":{"changeSettings":{"no":"noCatalogue"},"attach":{"no":"agentCannot"},
                       "findFiles":{"no":"agentCannot"},"fork":{"yes":true},"compact":{"yes":true}}
            }),
            "session_start_options" => {
                json!({"kind":"unavailable","reason":"storeUnavailable"})
            }
            "session_list" => {
                assert!(wire.contains("agentstudio-session-directory: 1\r\n"));
                assert_eq!(args["workspaceId"], WORKSPACE);
                if error {
                    return "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n".into();
                }
                json!({"partial":true,"sessions":[{"sessionId":SESSION,"machineId":"desktop",
                "title":"Native test","workspaceId":WORKSPACE,"endpoint":endpoint}]})
            }
            "session_focus" => json!({"accepted":true,"currentSwitchNumber":args["switchNumber"]}),
            "approval_decide" => {
                assert_eq!(args["requestId"], "r");
                assert_eq!(args["answer"], json!({"kind":"approval","optionId":1}));
                assert!(!*decided_elsewhere);
                *decided_elsewhere = true;
                json!({"kind":"alreadyDecided","reason":"declined elsewhere"})
            }
            "session_approvals_list" if *decided_elsewhere => json!({"status":"ready","items":[]}),
            "session_approvals_list" => json!({"status":"ready","items":[
                {"kind":"providerApproval","requestId":"r","title":"Read notebook",
                 "options":[{"id":1,"effect":"allow","label":"Once","lasts":"thisRequest","allowAlways":false}]},
                {"kind":"providerQuestion","requestId":"q","prompt":"Which notebook?",
                 "fields":[{"kind":"text","fieldId":1,"label":"Name","required":true}]}
            ]}),
            "session_activity" => {
                assert_eq!(args["targets"].as_array().unwrap().len(), 1);
                assert_eq!(args["targets"][0]["sessionId"], SESSION);
                json!({"rows":[{"target":args["targets"][0],"activity":{"state":"idle"}}]})
            }
            "session_search" => {
                assert_eq!(args["words"], "needle");
                json!({"kind":"ok","hits":[{"target":{"sessionId":SESSION,"endpoint":endpoint},
                "hit":{"historyId":"book","itemId":"m120","place":"120","revision":"1"},
                "matchedField":"userMessage","snippet":"match in history"}],"truncated":false})
            }
            "session_read_page" => {
                let (range, newer) = match args["selector"]["kind"].as_str().unwrap() {
                    "around" => {
                        assert_eq!(args["selector"]["hit"]["itemId"], "m120");
                        (91..=150, json!({"kind":"more","from":"150"}))
                    }
                    "newest" => (200..=200, json!({"kind":"exhausted"})),
                    other => panic!("unexpected page {other}"),
                };
                let messages: Vec<_> = range.map(|id| {
                let text = match id {
                    120 => "Earlier passage 120".to_owned(),
                    200 => "Native transcript".to_owned(),
                    _ => format!("History row {id}"),
                };
                json!({"items":[{"id":format!("m{id}"),"order":id.to_string(),"firstSeenAtMs":10,
                    "body":{"kind":"user","body":{"kind":"message","sender":"reader","text":{"text":text,"cut":false}}}}]})
            }).collect();
                json!({"kind":"ok","target":args["target"],"page":{
                "asOf":{"kind":"savedHistory","historyId":"book","event":"200"},"pinId":"pin",
                "messages":messages,"older":{"kind":"exhausted"},"newer":newer}})
            }
            "events_observe" => {
                assert!(wire.contains("agentstudio-waiting-details: 1\r\n"));
                assert!(wire.contains("agentstudio-turn-events: 1\r\n"));
                let head = if let Some(event) = catalog.as_deref().and_then(Script::baseline) {
                    let item = json!({"phase":"history","cursor":{"epoch":"9","sequence":"1"},"record":{"sequence":1,"event":event}});
                    format!("event: item\ndata: {item}\n\n")
                } else if catalog.as_deref().is_some_and(Script::queued) {
                    let item = json!({"phase":"history","cursor":{"epoch":"9","sequence":"1"},"record":{"sequence":1,"event":{"kind":"queueSnapshot","paused":null,"entries":[{"entryId":WORKSPACE,"state":"queued","version":1,"order":1,"preview":"attachment prompt"}]}}});
                    format!("event: item\ndata: {item}\n\n")
                } else {
                    String::new()
                };
                let snapshot = "event: snapshotEnd\ndata: {\"cursor\":{\"epoch\":\"9\",\"sequence\":\"1\"}}\n\n";
                let prefix = if let Some(page) = original.get("page") {
                    assert_eq!(page["target"], args["target"]);
                    let request = format!(
                        "POST /mcp HTTP/1.1\r\n\r\n{}",
                        json!({"id":rpc["id"],"params":{"name":"session_read_page","arguments":page}})
                    );
                    let page_response = response(
                        request.as_bytes(),
                        error,
                        decided_elsewhere,
                        starts,
                        catalog,
                    );
                    let body: Value =
                        serde_json::from_str(page_response.split_once("\r\n\r\n").unwrap().1)
                            .unwrap();
                    format!(
                        "event: recoveryEnd\ndata: {}\n\n",
                        json!(body["result"]["structuredContent"].to_string())
                    )
                } else {
                    String::new()
                };
                let event = format!("{prefix}{head}{snapshot}");
                return format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{event}\r\n",
                    event.len()
                );
            }
            _ => panic!("unexpected MCP call {name}"),
        }
    };
    let body=json!({"jsonrpc":"2.0","id":rpc["id"],"result":{"content":[{"type":"text","text":result.to_string()}],"structuredContent":result,"isError":result.get("mcpResult").and_then(Value::as_str)==Some("error")}}).to_string();
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

pub fn serve(relay: UnixStream, ready: Arc<AtomicBool>, error: bool) {
    serve_requests(relay, ready, error, None, None);
}

pub fn serve_empty(relay: UnixStream) -> Vec<String> {
    let mut attempts = Vec::new();
    serve_requests(relay, Arc::default(), false, Some(&mut attempts), None);
    attempts
}

pub fn serve_requests(
    relay: UnixStream,
    ready: Arc<AtomicBool>,
    error: bool,
    starts: Option<&mut Vec<String>>,
    catalog: Option<&mut dyn Script>,
) {
    serve_ordered(relay, ready, error, starts, catalog, None);
}
pub fn serve_ordered(
    mut relay: UnixStream,
    ready: Arc<AtomicBool>,
    error: bool,
    mut starts: Option<&mut Vec<String>>,
    mut catalog: Option<&mut dyn Script>,
    gate: Option<super::list_order::ListGate>,
) {
    let mut decided_elsewhere = false;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut head = [0; 9];
    let mut requests = std::collections::HashMap::<u32, Vec<u8>>::new();
    while relay.read_exact(&mut head).is_ok() {
        crate::shell_schedule::handoff();
        let [a, b, c, d, op, e, f, g, h] = head;
        let id = u32::from_le_bytes([a, b, c, d]);
        let mut data = vec![0; usize::try_from(u32::from_le_bytes([e, f, g, h])).unwrap()];
        relay.read_exact(&mut data).unwrap();
        match op {
            1 => {
                requests.insert(id, vec![]);
            }
            2 => {
                requests.get_mut(&id).unwrap().extend(data);
            }
            3 => {}
            4 => {
                requests.remove(&id);
                continue;
            }
            _ => panic!("invalid op"),
        }
        let Some(bytes) = requests.get(&id) else {
            continue;
        };
        let Some(cut) = bytes.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let length = std::str::from_utf8(&bytes[..cut])
            .unwrap()
            .lines()
            .filter_map(|s| s.split_once(": "))
            .find(|(key, _)| key.eq_ignore_ascii_case("content-length"))
            .unwrap()
            .1
            .parse::<usize>()
            .unwrap();
        if bytes.len() < cut + 4 + length {
            continue;
        }
        let request = requests.remove(&id).unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        // A full attachment append can exceed this socket's send buffer.
        // Read each block before asking the same thread to write more.
        let mut buf = vec![0; request.len()];
        for (input, output) in request.chunks(16384).zip(buf.chunks_mut(16384)) {
            client.write_all(input).unwrap();
            server.read_exact(output).unwrap();
        }
        let reply = response(
            &buf,
            error,
            &mut decided_elsewhere,
            starts.as_deref_mut(),
            &mut catalog,
        );
        let request_name = std::str::from_utf8(&buf)
            .unwrap()
            .split_once("\r\n\r\n")
            .unwrap()
            .1;
        let rpc: Value = serde_json::from_str(request_name).unwrap();
        let name = rpc["params"]["name"].as_str().unwrap();
        crate::shell_schedule::handoff();
        if catalog.as_deref_mut().is_some_and(|s| s.take_hold()) {
            if let Some(gate) = &gate {
                gate.reply(&mut relay, name, None);
            }
            continue;
        }
        if !ready.load(Ordering::SeqCst) {
            assert_eq!(id, 1);
            assert!(String::from_utf8_lossy(&buf).contains("session_list"));
            ready.store(true, Ordering::SeqCst);
        }
        server.write_all(reply.as_bytes()).unwrap();
        let mut payload = vec![0; reply.len()];
        client.read_exact(&mut payload).unwrap();
        let mut frame = Vec::new();
        for chunk in payload.chunks(agstui_opencode_transport::MAX_CHUNK_BYTES) {
            frame.extend(id.to_le_bytes());
            frame.push(2);
            frame.extend(u32::try_from(chunk.len()).unwrap().to_le_bytes());
            frame.extend(chunk);
        }
        if !reply.contains("text/event-stream") {
            frame.extend(id.to_le_bytes());
            frame.extend([3, 0, 0, 0, 0]);
        }
        if let Some(gate) = &gate {
            if !gate.reply(&mut relay, name, Some(frame)) {
                break;
            }
        } else if relay.write_all(&frame).is_err() {
            break;
        }
        if name == "events_observe"
            && let Some(peer) = catalog.as_deref_mut()
        {
            peer.watch_opened(id, &relay);
        }
    }
}
