use adapter_api::transport::Response;
use bytes::Bytes;
use futures_util::stream;
use serde_json::{Value, json};

pub(crate) enum MessageRoute<'a> {
    Page(&'a str),
    Message(&'a str, &'a str),
}

pub(crate) enum Route<'a> {
    Sessions,
    SessionMetadata(&'a str),
    Messages(MessageRoute<'a>),
    Prompt(&'a str),
    Interrupt(&'a str),
    Approvals {
        form: bool,
    },
    Decision {
        session: &'a str,
        request: &'a str,
        form: bool,
    },
    Events,
    Static(Response),
}

pub(crate) fn json_response(status: u16, value: Value) -> Response {
    let body = if status == 204 {
        Bytes::new()
    } else {
        Bytes::from(value.to_string())
    };
    Response {
        status,
        headers: vec![("content-type".into(), "application/json".into())],
        body: Box::pin(stream::once(async move { Ok(body) })),
    }
}
pub(crate) fn refusal(status: u16, reason: &str) -> Response {
    json_response(status, json!({"error":reason}))
}

pub(crate) fn route<'a>(method: &str, path: &'a str) -> Route<'a> {
    let parts = path.split('/').collect::<Vec<_>>();
    let location = json!({"directory":"/"});
    let catalog =
        |data| Route::Static(json_response(200, json!({"location":location,"data":data})));
    let reply = |value| Route::Static(json_response(200, value));
    match (method, parts.as_slice()) {
        (_, _) if path.starts_with("/api/pty") => {
            Route::Static(refusal(403, "remote PTY disabled"))
        }
        ("GET", ["", "api", "session"]) => Route::Sessions,
        ("GET", ["", "api", "session", "active"]) => reply(json!({"data":{}})),
        ("GET", ["", "api", "session", id]) => Route::SessionMetadata(id),
        ("GET", ["", "api", "session", id, "message"]) => Route::Messages(MessageRoute::Page(id)),
        ("GET", ["", "api", "session", id, "message", message_id]) if !message_id.is_empty() => {
            Route::Messages(MessageRoute::Message(id, message_id))
        }
        ("GET", ["", "api", "session", _, "inbox"]) => reply(json!({"data":[]})),
        ("POST", ["", "api", "session", id, "prompt"]) => Route::Prompt(id),
        ("POST", ["", "api", "session", id, "abort" | "interrupt"]) => Route::Interrupt(id),
        (
            "POST",
            [
                "",
                "api",
                "session",
                session,
                kind @ ("permission" | "form"),
                request,
                "reply",
            ],
        ) => Route::Decision {
            session,
            request,
            form: *kind == "form",
        },
        ("GET", ["", "api", "event"]) => Route::Events,
        ("GET", ["", "api", "form"]) => Route::Approvals { form: true },
        ("GET", ["", "api", "permission", "request"]) => Route::Approvals { form: false },
        ("GET", ["", "api", "info"]) => reply(
            json!({"version":"switchboard","pid":0,"urls":[],"paths":{"tmp":""},"capabilities":{"persistentPty":false}}),
        ),
        ("GET", ["", "api", "location"]) => reply(
            json!({"directory":"/","project":{"id":"switchboard","directory":"/","canonical":"/"}}),
        ),
        ("GET", ["", "api", "config" | "project"]) => reply(json!([])),
        ("GET", ["", "api", "vcs"]) => catalog(json!({"branch":{}})),
        ("GET", ["", "api", "mcp", "resource"]) => catalog(json!({"resources":[],"templates":[]})),
        (
            "GET",
            [
                "",
                "api",
                "agent" | "model" | "command" | "provider" | "plugin" | "skill" | "shell" | "mcp"
                | "reference" | "integration",
            ],
        ) => catalog(json!([])),
        // This in-memory adapter has no OpenCode V1 database to migrate.
        ("GET", ["", "api", "experimental", "migration", "v1"]) => {
            reply(json!({"status":"completed"}))
        }
        ("GET", ["", "api", "experimental", "job"]) => reply(json!({"data":[]})),
        ("POST", ["", "api", "rpc", "opencode.goal", "get"]) => reply(json!({"data":null})),
        ("POST", ["", "api", "session", _, "model"]) => {
            Route::Static(refusal(501, "model selection unavailable"))
        }
        _ => Route::Static(refusal(404, "unsupported OpenCode route")),
    }
}
