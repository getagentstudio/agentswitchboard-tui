use agentstudio_gateway_contract::{
    session_contract::{EndpointRef, SessionRef},
    session_read_wire::{PageSelector, ReadPageArguments},
};
use agstui_opencode_transport::{Fd3GatewayBackend, Fd3HttpClient, Fd3MuxClient, RelayError};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream, UnixStream},
    sync::{mpsc, watch},
    task::{JoinHandle, JoinSet},
};

pub fn target(id: &str) -> SessionRef {
    SessionRef {
        session_id: id.into(),
        endpoint: EndpointRef {
            endpoint_id: "codex-local".into(),
            service_id: "00000000-0000-0000-0000-000000000001".into(),
        },
    }
}

pub struct Fixture {
    pub backend: Arc<Fd3GatewayBackend>,
    pub pages: Arc<AtomicUsize>,
    pub cancelled: mpsc::Receiver<String>,
    active_streams: watch::Receiver<usize>,
    driver: JoinHandle<Result<(), RelayError>>,
    relay: JoinHandle<()>,
    server: JoinHandle<()>,
}
impl Fixture {
    pub async fn start() -> Self {
        Self::with_reply_edit(|_| {}).await
    }

    // Edit before encoding either MCP content copy, preserving the JSON-RPC ID.
    pub async fn with_reply_edit(edit: fn(&mut Value)) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (ui, launcher) = UnixStream::pair().unwrap();
        let (mux, driver) = Fd3MuxClient::new(ui);
        let pages = Arc::new(AtomicUsize::new(0));
        let count = pages.clone();
        let (tx, cancelled) = mpsc::channel(8);
        let (active, active_streams) = watch::channel(0);
        let server = tokio::spawn(async move {
            let mut calls = JoinSet::new();
            let pins = Arc::new(Mutex::new(SessionPins::default()));
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        calls.spawn(serve(accepted.unwrap().0, count.clone(), pins.clone(), tx.clone(), edit));
                    }
                    Some(result) = calls.join_next() => result.unwrap(),
                }
            }
        });
        Self {
            backend: Arc::new(Fd3GatewayBackend::new(Arc::new(Fd3HttpClient::new(mux)))),
            driver: tokio::spawn(driver),
            relay: tokio::spawn(relay(launcher, addr, active)),
            active_streams,
            server,
            pages,
            cancelled,
        }
    }
    pub async fn shutdown(mut self) {
        // Fixed-length bodies can finish before the relay forwards EOF.
        // Keep the mux alive until each stream has seen EOF or RESET.
        self.active_streams
            .wait_for(|count| *count == 0)
            .await
            .unwrap();
        drop(self.backend);
        self.driver.await.unwrap().unwrap();
        self.relay.await.unwrap();
        self.server.abort();
        assert!(self.server.await.unwrap_err().is_cancelled());
    }
}

async fn relay(socket: UnixStream, addr: SocketAddr, active: watch::Sender<usize>) {
    let (mut ui, mut output) = socket.into_split();
    let (tx, mut rx) = mpsc::channel::<(u32, Vec<u8>)>(8);
    let mut streams = HashMap::new();
    let mut high = 0;
    let mut readers = JoinSet::new();
    let mut pending = Vec::new();
    let mut buf = [0; 4096];
    enum Action {
        Request(usize),
        Response(u32, Vec<u8>),
        Finished(Result<(), tokio::task::JoinError>),
    }
    loop {
        let action = tokio::select! {
            read = ui.read(&mut buf) => Action::Request(read.unwrap()),
            Some((id,data)) = rx.recv() => Action::Response(id,data),
            Some(result) = readers.join_next() => Action::Finished(result),
        };
        match action {
            Action::Request(n) => {
                if n == 0 {
                    break;
                }
                pending.extend_from_slice(&buf[..n]);
                while let Some((head, _)) = pending.split_first_chunk::<9>() {
                    let [a, b, c, d, op, e, f, g, h] = *head;
                    let id = u32::from_le_bytes([a, b, c, d]);
                    let size = usize::try_from(u32::from_le_bytes([e, f, g, h])).unwrap();
                    assert!(id > 0 && size <= 16384);
                    if pending.len() < size + 9 {
                        break;
                    }
                    let bytes = pending.drain(..size + 9).skip(9).collect::<Vec<_>>();
                    match (op, size) {
                        (1, 0) => {
                            assert!(id > high && streams.len() < 8);
                            high = id;
                            let (mut receive, send) =
                                TcpStream::connect(addr).await.unwrap().into_split();
                            let tx = tx.clone();
                            let handle = readers.spawn(async move {
                                let mut buffer = vec![0; 16384];
                                loop {
                                    let n = receive.read(&mut buffer).await.unwrap();
                                    if tx.send((id, buffer[..n].to_vec())).await.is_err() || n == 0
                                    {
                                        break;
                                    }
                                }
                            });
                            streams.insert(id, (send, handle));
                            active.send_replace(streams.len());
                        }
                        (2, _) if id <= high => {
                            if let Some((send, _)) = streams.get_mut(&id) {
                                send.write_all(&bytes).await.unwrap()
                            }
                        }
                        (3, 0) if id <= high => {
                            if let Some((send, _)) = streams.get_mut(&id) {
                                send.shutdown().await.unwrap()
                            }
                        }
                        (4, 0) if id <= high => {
                            if let Some((_, reader)) = streams.remove(&id) {
                                reader.abort();
                                active.send_replace(streams.len());
                            }
                        }
                        _ => panic!("invalid client frame"),
                    }
                }
            }
            Action::Response(id, data) => {
                if !streams.contains_key(&id) {
                    continue;
                }
                let mut frame = id.to_le_bytes().to_vec();
                let eof = data.is_empty();
                frame.push(if eof {
                    streams.remove(&id);
                    3
                } else {
                    2
                });
                frame.extend(u32::try_from(data.len()).unwrap().to_le_bytes());
                frame.extend(data);
                output.write_all(&frame).await.unwrap();
                if eof {
                    active.send_replace(streams.len());
                }
            }
            Action::Finished(result) => {
                if let Err(e) = result {
                    assert!(e.is_cancelled())
                }
            }
        }
    }
    readers.shutdown().await;
}

async fn serve(
    socket: TcpStream,
    count: Arc<AtomicUsize>,
    pins: Arc<Mutex<SessionPins>>,
    cancelled: mpsc::Sender<String>,
    edit: fn(&mut Value),
) {
    let mut socket = BufReader::new(socket);
    let mut line = String::new();
    socket.read_line(&mut line).await.unwrap();
    assert_eq!(line, "POST /mcp HTTP/1.1\r\n");
    let mut headers = HashMap::new();
    loop {
        line.clear();
        socket.read_line(&mut line).await.unwrap();
        if line == "\r\n" {
            break;
        }
        let (key, value) = line.trim().split_once(": ").unwrap();
        headers.insert(key.to_ascii_lowercase(), value.to_owned());
    }
    assert_eq!(headers["host"], "agentstudio-gateway.invalid");
    assert_eq!(headers["agentstudio-wire-version"], "1");
    assert_eq!(headers["connection"], "close");
    assert_eq!(headers["content-type"], "application/json");
    let mut wire = vec![0; headers["content-length"].parse().unwrap()];
    socket.read_exact(&mut wire).await.unwrap();
    let request: Value = serde_json::from_slice(&wire).unwrap();
    assert_eq!(request["method"], "tools/call");
    assert_eq!(request["jsonrpc"], "2.0");
    let tool = request["params"]["name"].as_str().unwrap();
    let args = &request["params"]["arguments"];
    let mut result = match tool {
        "session_list" => {
            json!({"partial":true,"sessions":(["ses_one","ses_two"].map(|id|json!({"sessionId":id,"machineId":"m","title":"title","endpoint":target(id).endpoint})))})
        }
        "session_focus" => json!({"accepted":true,"currentSwitchNumber":args["switchNumber"]}),
        "session_read_page" => {
            count.fetch_add(1, Ordering::SeqCst);
            pins.lock()
                .unwrap()
                .page(serde_json::from_value(args.clone()).unwrap())
        }
        "session_search" => {
            assert_eq!(args["words"], "needle");
            assert_eq!(args["scope"]["endpoint"], json!(target("ses_one").endpoint));
            json!({"kind":"ok","hits":[],"truncated":true})
        }
        "session_command_submit" | "session_command_interrupt" => {
            let kind = if tool == "session_command_submit" {
                "autoPrompt"
            } else {
                "interruptTurn"
            };
            assert_eq!(args["request"]["action"]["kind"], kind);
            assert_eq!(args["target"], json!(target("ses_one")));
            json!({"commandId":args["request"]["requestId"],"outcome":{"kind":"onRecord","receipt":9007199254740993u64}})
        }
        "session_command_body_range" => {
            assert_eq!(args["request"]["start"], 10);
            json!({"commandId":args["commandId"],"outcome":{"kind":"read"}})
        }
        "session_command_status" => {
            json!({"commandId":args["commandId"],"outcome":{"kind":"unknownCommand"}})
        }
        "session_approvals_list" => json!({"status":"unavailable","reason":"offline"}),
        "approval_decide" => {
            assert_eq!(args["requestId"], "req");
            assert_eq!(args["answer"], json!({"kind":"approval","optionId":7}));
            json!({"kind":"savedDecision"})
        }
        "session_create" => {
            assert_eq!(args["agentProgram"], "codex");
            json!({"status":"refused","reason":"machineOffline","detail":"offline"})
        }
        "session_capabilities" => json!({
            "agentProgram":"codex", "state":"loaded","current":{},
            "models":[], "modes":[], "skills":[], "commands":[],
            "attachments":{"mediaTypes":[],"maxBytes":0,"maxCount":32,"measured":false},
            "can":{"changeSettings":{"no":"noCatalogue"},"attach":{"no":"agentCannot"},
                   "findFiles":{"no":"agentCannot"},"fork":{"yes":true},"compact":{"yes":true}}
        }),
        "events_observe" => {
            assert_eq!(
                args,
                &json!({"target":target("ses_one"),"timeoutSeconds":86400,"maxBytes":1048576,"maxEvents":4096})
            );
            assert_eq!(headers["accept"], "text/event-stream");
            let data = concat!(
                "event: item\ndata: {\"phase\":\"history\",\"cursor\":{\"epoch\":\"9\",\"sequence\":\"9007199254740993\"},",
                "\"record\":{\"sequence\":9007199254740993,\"event\":{\"kind\":\"itemCompleted\",\"itemId\":\"earlier\"}}}\n\n",
                "event: snapshotEnd\ndata: {\"cursor\":{\"epoch\":\"9\",\"sequence\":\"9007199254740993\"}}\n\n",
                "event: item\ndata: {\"phase\":\"live\",\"cursor\":{\"epoch\":\"9\",\"sequence\":\"9007199254740994\"},\"record\":{\"sequence\":9007199254740994,\"event\":{\"kind\":\"turnStarted\",\"turnId\":\"turn-a\",\"inputId\":\"user\"}}}\n\n"
            );
            socket.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{data}\r\n",data.len()).as_bytes()).await.unwrap();
            assert_eq!(socket.read(&mut [0]).await.unwrap(), 0);
            cancelled.send(tool.into()).await.unwrap();
            return;
        }
        _ => panic!("unexpected tool {tool}"),
    };
    assert_eq!(headers["accept"], "application/json");
    edit(&mut result);
    let body = json!({
        "jsonrpc":"2.0","id":request["id"],
        "result":{"content":[{"type":"text","text":result.to_string()}],
                  "structuredContent":result,"isError":false}
    })
    .to_string();
    let framing = if tool == "session_list" {
        format!(
            "Transfer-Encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n0\r\nX-End: yes\r\n\r\n",
            body.len()
        )
    } else {
        format!("Content-Length: {}\r\n\r\n{body}", body.len())
    };
    socket
        .get_mut()
        .write_all(
            format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{framing}").as_bytes(),
        )
        .await
        .unwrap();
}

#[derive(Default)]
struct SessionPins {
    next_id: usize,
    active: HashMap<SessionRef, (String, u64)>,
}

impl SessionPins {
    fn page(&mut self, args: ReadPageArguments) -> Value {
        let (end, pin) = match args.selector {
            PageSelector::Newest => (5000, self.fresh_pin(&args.target, 4901)),
            PageSelector::OlderThan { before, pin_id } => {
                let Some((_, oldest)) = self
                    .active
                    .get_mut(&args.target)
                    .filter(|(current, oldest)| *current == pin_id && *oldest == before.0)
                else {
                    return json!({"kind":"startAgain","target":args.target,"reason":"pinExpired"});
                };
                *oldest = before.0.checked_sub(100).unwrap();
                (before.0 - 1, pin_id)
            }
            PageSelector::Around { hit } => {
                assert_eq!(args.message_limit, 100);
                (hit.place.0 + 50, "around".to_owned())
            }
            PageSelector::NewestThroughHit { hit } => {
                assert_eq!(args.message_limit, 600);
                (hit.place.0 + 99, self.fresh_pin(&args.target, hit.place.0))
            }
        };
        let start = end - 99;
        let rows = (start..=end).map(|n| json!({"items":[{
            "id":format!("m{n}"), "order":n.to_string(), "firstSeenAtMs":10,
            "body":{"kind":"user","body":{
                "kind":"message","sender":"reader","text":{"text":format!("row {n}"),"cut":false}
            }}
        }]})).collect::<Vec<_>>();
        let edge = |from: u64, more: bool| {
            if more {
                json!({"kind":"more","from":from.to_string()})
            } else {
                json!({"kind":"exhausted"})
            }
        };
        json!({"kind":"ok","target":args.target,"page":{
            "asOf":{"kind":"savedHistory","historyId":"book","event":"5000"},
            "pinId":pin,"messages":rows,"older":edge(start,start>1),"newer":edge(end,end<5000)
        }})
    }

    fn fresh_pin(&mut self, target: &SessionRef, oldest: u64) -> String {
        self.next_id += 1;
        let pin = format!("pin-{}", self.next_id);
        self.active.insert(target.clone(), (pin.clone(), oldest));
        pin
    }
}
