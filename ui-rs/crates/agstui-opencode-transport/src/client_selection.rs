//! The window's selected session, home choices and pending start.
use agentstudio_gateway_contract::{
    session_commands_ext_wire::{
        SessionCreateArguments,
        client::{AgentProgram, SessionCapabilities, StartOptions},
    },
    session_contract::{EndpointRef, SessionRef},
    session_list_wire::{ListedMachine, ListedSession, ListedWorkspace},
};
use serde::Deserialize;
use serde_json::{Value, json};

pub(crate) enum CatalogNotice {
    OlderRouter(String),
    ChoicesUnavailable(String),
}

#[derive(Default)]
pub(crate) struct ClientSelection {
    pub machines: Option<Vec<ListedMachine>>,
    pub workspaces: Option<Vec<ListedWorkspace>>,
    pub last: Option<ListedSession>,
    pub workspace: Option<String>,
    pub folder: Option<String>,
    pub current: Option<(SessionRef, SessionCapabilities)>,
    pub mode: Option<(SessionRef, String)>,
    pub attempt: Option<SessionCreateArguments>,
    pub alias: Option<(String, SessionRef)>,
    pub pending: Option<String>,
    pub home: Option<HomeCatalog>,
    pub catalog_notice: Option<CatalogNotice>,
}
pub(crate) fn program(agent: AgentProgram) -> (&'static str, &'static str) {
    match agent {
        AgentProgram::Claude => ("claude", "Claude"),
        AgentProgram::Cursor => ("cursor", "Cursor"),
        AgentProgram::Antigravity => ("antigravity", "Antigravity"),
        AgentProgram::Codex => ("codex", "Codex"),
    }
}
pub(crate) fn selection(caps: &SessionCapabilities) -> (String, Value) {
    let (id, _) = program(caps.agent_program);
    let current = &caps.current;
    let model = if caps.models.is_empty() {
        "default"
    } else {
        current.model.as_deref().unwrap_or("default")
    };
    (
        format!("{id}/{}", current.mode.as_deref().unwrap_or("auto")),
        json!({"providerID":id,"id":model,"variant":current.effort}),
    )
}
impl ClientSelection {
    pub fn describe(&self, target: &SessionRef, info: &mut Value) {
        if let Some((_, caps)) = self
            .current
            .as_ref()
            .filter(|(session, _)| session == target)
        {
            let (agent, model) = selection(caps);
            if let Some(fields) = info.as_object_mut() {
                fields.insert("agent".into(), agent.into());
                fields.insert("model".into(), model);
                fields.insert("location".into(),json!({"directory":caps.working_directory.as_deref().unwrap_or("folder not known")}));
            }
        }
    }
    pub fn resolve(&self, id: &str) -> String {
        self.alias
            .as_ref()
            .filter(|(local, _)| local == id)
            .map_or_else(|| id.to_owned(), |(_, target)| target.session_id.clone())
    }
}
pub(crate) struct HomeCatalog {
    pub endpoint: EndpointRef,
    pub workspace: String,
    pub result: std::sync::Arc<tokio::sync::OnceCell<Result<StartOptions, String>>>,
}

pub(crate) struct Home {
    pub machine: String,
    pub label: String,
    pub endpoint: EndpointRef,
    pub workspaces: Vec<String>,
    pub workspace: Option<String>,
    pub folder: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct StartInput {
    pub id: String,
    pub agent: String,
    pub model: adapter_api::generated::ModelRef,
}
