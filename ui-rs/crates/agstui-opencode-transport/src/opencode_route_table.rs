use crate::session_folder::{PROJECT_FOLDER, UNREPORTED_FOLDER};
use adapter_api::transport::Response;
use bytes::Bytes;
use futures_util::stream;
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};

const SWITCHBOARD_ID: &str = "switchboard";
const GATEWAY_MODEL_ID: &str = "gateway";

// The composer needs the same model identity as projected assistant messages.
// The gateway does not report upstream token limits or prices.
pub(crate) fn gateway_model() -> Value {
    json!({
        "id": GATEWAY_MODEL_ID, "modelID": GATEWAY_MODEL_ID, "providerID": SWITCHBOARD_ID,
        "name": "Gateway", "status": "active", "enabled": true,
        "capabilities": {"tools": false, "input": ["text"], "output": ["text"]},
        "limit": {"context": 0, "output": 0},
        "variants": [], "time": {"released": 0}, "cost": []
    })
}

#[derive(Clone, Copy)]
pub(crate) enum ActionRoute<'a> {
    Delete(&'a str),
    Update(&'a str),
    Rename,
    Fork,
    Compact,
    Close,
    Reopen,
    Archive,
    SideChat,
    CloseSideChat(&'a str),
    Rewind,
}

pub(crate) enum MessageRoute<'a> {
    Page(&'a str),
    Message(&'a str, &'a str),
}

pub(crate) enum Route<'a> {
    Sessions,
    ActiveSessions,
    SessionMetadata(&'a str),
    View(&'a str),
    Messages(MessageRoute<'a>),
    SwitchAgent(&'a str),
    SwitchModel(&'a str),
    Command(&'a str),
    Prompt(&'a str),
    Inbox(&'a str),
    Action(&'a str, ActionRoute<'a>),
    Approvals { form: bool },
    FormAnswer { session: &'a str, request: &'a str },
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

// OpenCode commits its selection before sending a prompt. Only reasserting
// the catalog defaults is a no-op, so neither route changes gateway state.
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum SelectionRequest {
    Agent(String),
    Model(Box<RawValue>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestedModel {
    #[serde(rename = "providerID")]
    provider_id: String,
    id: String,
    variant: Option<String>,
}

pub(crate) fn switch_agent(body: &[u8]) -> Response {
    match serde_json::from_slice(body) {
        Ok(SelectionRequest::Agent(agent)) if agent == SWITCHBOARD_ID => {
            json_response(204, Value::Null)
        }
        _ => refusal(501, "agent selection unavailable"),
    }
}

pub(crate) fn switch_model(body: &[u8]) -> Response {
    // Serde also accepts positional arrays for structs. Require an object and
    // decode the original bytes so duplicate model fields are rejected.
    if let Ok(SelectionRequest::Model(raw)) = serde_json::from_slice(body)
        && raw.get().starts_with('{')
        && let Ok(model) = serde_json::from_str::<RequestedModel>(raw.get())
        && model.provider_id == SWITCHBOARD_ID
        && model.id == GATEWAY_MODEL_ID
        && model.variant.is_none()
    {
        return json_response(204, Value::Null);
    }
    refusal(501, "model selection unavailable")
}

pub(crate) fn route<'a>(method: &str, path: &'a str) -> Route<'a> {
    use ActionRoute as Action;
    let parts = path.split('/').collect::<Vec<_>>();
    let location = json!({"directory":UNREPORTED_FOLDER});
    let catalog =
        |data| Route::Static(json_response(200, json!({"location":location,"data":data})));
    let reply = |value| Route::Static(json_response(200, value));
    match (method, parts.as_slice()) {
        (_, _) if path.starts_with("/api/pty") => {
            Route::Static(refusal(403, "remote PTY disabled"))
        }
        ("GET", ["", "api", "session"]) => Route::Sessions,
        ("GET", ["", "api", "session", "active"]) => Route::ActiveSessions,
        ("GET", ["", "api", "session", id]) => Route::SessionMetadata(id),
        ("GET", ["", "api", "session", id, "message"]) => Route::Messages(MessageRoute::Page(id)),
        ("GET", ["", "api", "session", id, "message", message_id]) if !message_id.is_empty() => {
            Route::Messages(MessageRoute::Message(id, message_id))
        }
        ("GET", ["", "api", "session", id, "inbox"]) => Route::Inbox(id),
        ("DELETE", ["", "api", "session", id, "inbox", entry]) => {
            Route::Action(id, Action::Delete(entry))
        }
        ("PATCH", ["", "api", "session", id, "inbox", entry]) => {
            Route::Action(id, Action::Update(entry))
        }
        ("PATCH", ["", "api", "session", id]) => Route::Action(id, Action::Rename),
        ("POST", ["", "api", "session", id, "fork"]) => Route::Action(id, Action::Fork),
        ("POST", ["", "api", "session", id, "compact"]) => Route::Action(id, Action::Compact),
        ("POST", ["", "api", "session", id, "reopen"]) => Route::Action(id, Action::Reopen),
        ("POST", ["", "api", "session", id, "close"]) => Route::Action(id, Action::Close),
        ("POST", ["", "api", "session", id, "archive"]) => Route::Action(id, Action::Archive),
        ("POST", ["", "api", "session", id, "side-chat"]) => Route::Action(id, Action::SideChat),
        ("DELETE", ["", "api", "session", id, "side-chat", thread]) => {
            Route::Action(id, Action::CloseSideChat(thread))
        }
        ("POST", ["", "api", "session", id, "view"]) => Route::View(id),
        ("POST", ["", "api", "session", id, "revert", "stage" | "commit"])
        | ("DELETE", ["", "api", "session", id, "revert"]) => Route::Action(id, Action::Rewind),
        ("POST", ["", "api", "session", id, "agent"]) => Route::SwitchAgent(id),
        ("POST", ["", "api", "session", id, "model"]) => Route::SwitchModel(id),
        ("POST", ["", "api", "session", id, "command"]) => Route::Command(id),
        ("POST", ["", "api", "session", id, "prompt"]) => Route::Prompt(id),
        ("POST", ["", "api", "session", _, "abort" | "interrupt"]) => Route::Static(json_response(
            409,
            json!({"message":"Use Switchboard interrupt to stop a named turn","error":"Use Switchboard interrupt to stop a named turn"}),
        )),
        ("POST", ["", "api", "session", session, "form", request, "reply"]) => {
            Route::FormAnswer { session, request }
        }
        ("POST", ["", "api", "session", _, "permission", _, "reply"]) => Route::Static(refusal(
            409,
            "decide this request in the approval dialog (F7)",
        )),
        ("GET", ["", "api", "event"]) => Route::Events,
        ("GET", ["", "api", "form"]) => Route::Approvals { form: true },
        ("GET", ["", "api", "permission", "request"]) => Route::Approvals { form: false },
        ("GET", ["", "api", "info"]) => reply(
            json!({"version":"switchboard","pid":0,"urls":[],"paths":{"tmp":""},"capabilities":{"persistentPty":false}}),
        ),
        ("GET", ["", "api", "location"]) => reply(
            json!({"directory":UNREPORTED_FOLDER,"project":{"id":"switchboard","directory":PROJECT_FOLDER,"canonical":PROJECT_FOLDER}}),
        ),
        ("GET", ["", "api", "config" | "project"]) => reply(json!([])),
        ("GET", ["", "api", "vcs"]) => catalog(json!({"branch":{}})),
        ("GET", ["", "api", "mcp", "resource"]) => catalog(json!({"resources":[],"templates":[]})),
        ("GET", ["", "api", "agent"]) => catalog(json!([{
            "id": SWITCHBOARD_ID, "name": "Switchboard", "mode": "primary", "hidden": false,
            "model": {"providerID": SWITCHBOARD_ID, "id": GATEWAY_MODEL_ID},
            "request": {"settings": {}, "headers": {}, "body": {}}, "permissions": []
        }])),
        ("GET", ["", "api", "provider"]) => catalog(json!([{
            "id": SWITCHBOARD_ID, "name": "Switchboard", "activation": "auto",
            "package": "agstui-opencode-transport"
        }])),
        ("GET", ["", "api", "model"]) => catalog(json!([gateway_model()])),
        ("GET", ["", "api", "model", "default"]) => catalog(gateway_model()),
        (
            "GET",
            [
                "",
                "api",
                "command" | "plugin" | "skill" | "shell" | "mcp" | "reference" | "integration",
            ],
        ) => catalog(json!([])),
        // This in-memory adapter has no OpenCode V1 database to migrate.
        ("GET", ["", "api", "experimental", "migration", "v1"]) => {
            reply(json!({"status":"completed"}))
        }
        ("GET", ["", "api", "experimental", "job"]) => reply(json!({"data":[]})),
        ("POST", ["", "api", "rpc", "opencode.goal", "get"]) => reply(json!({"data":null})),
        _ => Route::Static(refusal(404, "unsupported OpenCode route")),
    }
}

#[cfg(test)]
#[path = "opencode_route_table_test.rs"]
mod tests;
