//! The screen's side of a gateway process: `/mcp` tool calls over the gateway's real Unix
//! socket on HTTP/1.1, and an `events_observe` stream read frame by frame as the shim reads
//! its server-sent events.

use std::path::Path;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::net::UnixStream;

async fn post(socket: &Path, tool: &str, arguments: Value, stream: bool) -> Response<Incoming> {
    let connection = UnixStream::connect(socket).await.unwrap();
    let (mut sender, driver) = hyper::client::conn::http1::handshake(TokioIo::new(connection))
        .await
        .unwrap();
    tokio::spawn(driver);
    let body = json!({
        "jsonrpc": "2.0",
        "id": tool,
        "method": "tools/call",
        "params": { "name": tool, "arguments": arguments },
    })
    .to_string();
    let mut request = Request::post("/mcp")
        .header("Host", "gateway")
        .header("AgentStudio-Wire-Version", "1");
    if stream {
        request = request
            .header("Accept", "text/event-stream")
            .header("agentstudio-turn-events", "1");
    }
    sender
        .send_request(request.body(Full::new(Bytes::from(body))).unwrap())
        .await
        .unwrap()
}

/// One tool call on its own connection: the status and the JSON body (`Null` if none).
pub async fn tool_call(socket: &Path, tool: &str, arguments: Value) -> (StatusCode, Value) {
    let response = post(socket, tool, arguments, false).await;
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

/// One server-sent event: its name and its data.
#[derive(Clone, Debug)]
pub struct GatewayEvent {
    pub name: String,
    pub data: Value,
}

/// An open `events_observe` stream.
pub struct ObservationEvents {
    body: Incoming,
    pending: String,
}

impl ObservationEvents {
    /// Opens the screen's watch of `target` as the shim attaches: the newest page (up to the
    /// ordinary page limit), then live, with the response's whole event budget.
    pub async fn open(socket: &Path, target: Value) -> Self {
        let response = post(
            socket,
            "events_observe",
            json!({
                "target": target,
                "timeoutSeconds": 60,
                "maxEvents": 4096,
                "maxBytes": 1_048_576,
            }),
            true,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        Self {
            body: response.into_body(),
            pending: String::new(),
        }
    }

    /// The next event other than a heartbeat, or `None` once the stream ended.
    pub async fn next(&mut self) -> Option<GatewayEvent> {
        loop {
            if let Some(end) = self.pending.find("\n\n") {
                let block: String = self.pending.drain(..end + 2).collect();
                let event = parse_event(&block);
                if event.name != "heartbeat" {
                    return Some(event);
                }
                continue;
            }
            let frame = self.body.frame().await?.unwrap();
            if let Ok(data) = frame.into_data() {
                self.pending.push_str(std::str::from_utf8(&data).unwrap());
            }
        }
    }
}

fn parse_event(block: &str) -> GatewayEvent {
    let mut name = String::new();
    let mut data = String::new();
    for line in block.lines() {
        if let Some(rest) = line.strip_prefix("event: ") {
            rest.clone_into(&mut name);
        } else if let Some(rest) = line.strip_prefix("data: ") {
            data.push_str(rest);
        }
    }
    GatewayEvent {
        name,
        data: serde_json::from_str(&data).unwrap_or(Value::Null),
    }
}

/// The Router item an `item` event carries, as JSON.
pub fn item_of(event: &GatewayEvent) -> Value {
    assert_eq!(event.name, "item", "{event:?}");
    event.data["record"]["event"]["item"].clone()
}
