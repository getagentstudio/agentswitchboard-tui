use crate::session_folder::{PROJECT_FOLDER, UNREPORTED_FOLDER};
use adapter_api::transport::Response;
use bytes::Bytes;
use futures_util::stream;
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};

const UNKNOWN_SELECTION: &str = "not known yet";
const SWITCHBOARD_ID: &str = "switchboard";
const GATEWAY_MODEL_ID: &str = "gateway";

// The composer needs the same model identity as projected assistant messages.
// The gateway does not report upstream token limits or prices.
pub(crate) fn gateway_model() -> Value {
    json!({
        "id": GATEWAY_MODEL_ID, "modelID": GATEWAY_MODEL_ID, "providerID": SWITCHBOARD_ID,
        "name": UNKNOWN_SELECTION, "status": "active", "enabled": true,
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

/// The source of a served answer is the operation that reads it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Capability {
    LocalUi,
    SessionDirectory,
    SessionCommands,
    AgentCatalog,
    Requests,
    FolderSelection,
    Editor,
    PluginList,
    Projects,
    ToolServers,
    ToolResources,
    References,
    Integrations,
    Shell,
    Usage,
    Diff,
    Export,
    Worktrees,
    Automations,
    ProviderConnection,
    Rewind,
    SideChat,
    PluginManagement,
    Pairing,
    Web,
    Reload,
    RemoteTerminal,
    Unknown,
}

#[derive(Debug)]
pub enum Answer<T> {
    Served(T),
    ProtocolFact(&'static str, T),
    NotServed(Capability),
}

impl Capability {
    pub fn declaration(self) -> Answer<Self> {
        use Capability as C;
        match self {
            C::LocalUi
            | C::SessionDirectory
            | C::SessionCommands
            | C::AgentCatalog
            | C::Requests
            | C::FolderSelection
            | C::Editor
            | C::Projects
            | C::PluginList => Answer::Served(self),
            C::Pairing | C::Web | C::Reload => Answer::NotServed(self), // Permanently removed by owner, D229/D231.
            C::ToolServers
            | C::ToolResources
            | C::References
            | C::Integrations
            | C::Shell
            | C::Usage
            | C::Diff
            | C::Export
            | C::Worktrees
            | C::Automations
            | C::ProviderConnection
            | C::Rewind
            | C::SideChat
            | C::PluginManagement
            | C::RemoteTerminal
            | C::Unknown => Answer::NotServed(self),
        }
    }
    fn unavailable(self) -> Response {
        use Capability as C;
        match self {
            // location_reads joins these reads. A refusal aborts every catalog.
            C::ToolServers | C::References | C::Integrations | C::Shell | C::ToolResources => {
                let data = if self == C::ToolResources {
                    json!({"resources":[],"templates":[]})
                } else {
                    json!([])
                };
                json_response(
                    200,
                    json!({"location":{"directory":UNREPORTED_FOLDER},"data":data}),
                )
            }
            C::RemoteTerminal => refusal(403, "remote PTY disabled"),
            C::Unknown => refusal(404, "unsupported OpenCode route"),
            C::Rewind => refusal(403, "Rewind is unavailable."),
            _ => refusal(501, &format!("{self:?} unavailable")),
        }
    }
}

pub(crate) enum Route<'a> {
    Projects,
    FindFiles,
    StartSession,
    Folders,
    Catalog { name: &'a str, initial: Response },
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
        Ok(SelectionRequest::Agent(agent)) if agent == UNKNOWN_SELECTION => {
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
    match declaration(method, path) {
        Answer::Served(source) | Answer::ProtocolFact(_, source) => source,
        Answer::NotServed(capability) => Route::Static(capability.unavailable()),
    }
}

fn declaration<'a>(method: &str, path: &'a str) -> Answer<Route<'a>> {
    use ActionRoute as Action;
    use Answer::{NotServed, ProtocolFact, Served};
    use Capability as C;
    let parts = path.split('/').collect::<Vec<_>>();
    let location = json!({"directory":UNREPORTED_FOLDER});
    let reply = |reason, value| ProtocolFact(reason, Route::Static(json_response(200, value)));
    let catalog = |reason, data| reply(reason, json!({"location":location,"data":data}));
    let agent_catalog = |data| {
        Served(Route::Catalog {
            name: path.strip_prefix("/api/").unwrap_or(path),
            initial: json_response(200, json!({"location":location,"data":data})),
        })
    };
    match (method, parts.as_slice()) {
        ("GET", ["", "api", "fs", "find"]) => Served(Route::FindFiles),
        ("GET" | "POST", ["", "api", "switchboard", "folder"]) => Served(Route::Folders),
        ("POST", ["", "api", "session"]) => Served(Route::StartSession),
        (_, _) if path.starts_with("/api/pty") => NotServed(C::RemoteTerminal),
        ("GET", ["", "api", "session"]) => Served(Route::Sessions),
        ("GET", ["", "api", "session", "active"]) => Served(Route::ActiveSessions),
        ("GET", ["", "api", "session", id]) => Served(Route::SessionMetadata(id)),
        ("GET", ["", "api", "session", id, "message"]) => {
            Served(Route::Messages(MessageRoute::Page(id)))
        }
        ("GET", ["", "api", "session", id, "message", message_id]) if !message_id.is_empty() => {
            Served(Route::Messages(MessageRoute::Message(id, message_id)))
        }
        ("GET", ["", "api", "session", id, "inbox"]) => Served(Route::Inbox(id)),
        ("DELETE", ["", "api", "session", id, "inbox", entry]) => {
            Served(Route::Action(id, Action::Delete(entry)))
        }
        ("PATCH", ["", "api", "session", id, "inbox", entry]) => {
            Served(Route::Action(id, Action::Update(entry)))
        }
        ("PATCH", ["", "api", "session", id]) => Served(Route::Action(id, Action::Rename)),
        ("POST", ["", "api", "session", id, "fork"]) => Served(Route::Action(id, Action::Fork)),
        ("POST", ["", "api", "session", id, "compact"]) => {
            Served(Route::Action(id, Action::Compact))
        }
        ("POST", ["", "api", "session", id, "reopen"]) => Served(Route::Action(id, Action::Reopen)),
        ("POST", ["", "api", "session", id, "close"]) => Served(Route::Action(id, Action::Close)),
        ("POST", ["", "api", "session", id, "archive"]) => {
            Served(Route::Action(id, Action::Archive))
        }
        ("POST", ["", "api", "session", id, "side-chat"]) => {
            Served(Route::Action(id, Action::SideChat))
        }
        ("DELETE", ["", "api", "session", id, "side-chat", thread]) => {
            Served(Route::Action(id, Action::CloseSideChat(thread)))
        }
        ("POST", ["", "api", "session", id, "view"]) => Served(Route::View(id)),
        ("POST", ["", "api", "session", id, "revert", "stage" | "commit"])
        | ("DELETE", ["", "api", "session", id, "revert"]) => ProtocolFact(
            "R58 requires the Router refusal without changing history",
            Route::Action(id, Action::Rewind),
        ),
        ("POST", ["", "api", "session", id, "agent"]) => Served(Route::SwitchAgent(id)),
        ("POST", ["", "api", "session", id, "model"]) => Served(Route::SwitchModel(id)),
        ("POST", ["", "api", "session", id, "command"]) => Served(Route::Command(id)),
        ("POST", ["", "api", "session", id, "prompt"]) => Served(Route::Prompt(id)),
        ("POST", ["", "api", "session", _, "abort" | "interrupt"]) => ProtocolFact(
            "Only a named turn can be interrupted",
            Route::Static(json_response(
                409,
                json!({"message":"Use Switchboard interrupt to stop a named turn","error":"Use Switchboard interrupt to stop a named turn"}),
            )),
        ),
        ("POST", ["", "api", "session", session, "form", request, "reply"]) => {
            Served(Route::FormAnswer { session, request })
        }
        ("POST", ["", "api", "session", _, "permission", _, "reply"]) => ProtocolFact(
            "Only the request dialog owns approval",
            Route::Static(refusal(409, "decide this request in the approval dialog")),
        ),
        ("GET", ["", "api", "event"]) => Served(Route::Events),
        ("GET", ["", "api", "form"]) => Served(Route::Approvals { form: true }),
        ("GET", ["", "api", "permission", "request"]) => Served(Route::Approvals { form: false }),
        ("GET", ["", "api", "info"]) => reply(
            "In-process adapter with no listening server or persistent PTY",
            json!({"version":env!("CARGO_PKG_VERSION"),"pid":std::process::id(),"urls":[],"paths":{"tmp":""},"capabilities":{"persistentPty":false}}),
        ),
        ("GET", ["", "api", "location"]) => reply(
            "Unreported launch location and local editor root",
            json!({"directory":UNREPORTED_FOLDER,"project":{"id":crate::session_folder::UNKNOWN_PROJECT,"directory":PROJECT_FOLDER,"canonical":PROJECT_FOLDER}}),
        ),
        ("GET", ["", "api", "config"]) => {
            reply("Configuration is supplied by the native client", json!([]))
        }
        ("GET", ["", "api", "project"]) => Served(Route::Projects),
        ("GET", ["", "api", "vcs"]) => {
            catalog("The gateway makes no branch claim", json!({"branch":{}}))
        }
        ("GET", ["", "api", "mcp", "resource"]) => NotServed(C::ToolResources),
        ("GET", ["", "api", "agent"]) => agent_catalog(json!([{
            "id": UNKNOWN_SELECTION, "name": UNKNOWN_SELECTION, "mode": "primary", "hidden": false,
            "model": {"providerID": SWITCHBOARD_ID, "id": GATEWAY_MODEL_ID},
            "request": {"settings": {}, "headers": {}, "body": {}}, "permissions": []
        }])),
        ("GET", ["", "api", "provider"]) => agent_catalog(json!([{
            "id": SWITCHBOARD_ID, "name": UNKNOWN_SELECTION, "activation": "auto",
            "package": "agstui-opencode-transport"
        }])),
        ("GET", ["", "api", "model"]) => agent_catalog(json!([gateway_model()])),
        ("GET", ["", "api", "model", "default"]) => agent_catalog(gateway_model()),
        ("GET", ["", "api", "command" | "skill"]) => agent_catalog(json!([])),
        ("GET", ["", "api", "plugin"]) => catalog(
            "The adapter hosts no server plugins. UI plugins belong to OpenCode.",
            json!([]),
        ),
        ("GET", ["", "api", "shell"]) => NotServed(C::Shell),
        ("GET", ["", "api", "mcp"]) => NotServed(C::ToolServers),
        ("GET", ["", "api", "reference"]) => NotServed(C::References),
        ("GET", ["", "api", "integration"]) => NotServed(C::Integrations),
        // This in-memory adapter has no OpenCode V1 database to migrate.
        ("GET", ["", "api", "experimental", "migration", "v1"]) => {
            reply("No V1 database to migrate", json!({"status":"completed"}))
        }
        ("GET", ["", "api", "experimental", "job"]) => NotServed(C::Automations),
        ("POST", ["", "api", "rpc", "opencode.goal", "get"]) => reply(
            "The adapter has no OpenCode goal store",
            json!({"data":null}),
        ),
        _ => NotServed(C::Unknown),
    }
}

#[cfg(test)]
#[path = "opencode_route_table_test.rs"]
mod tests;
