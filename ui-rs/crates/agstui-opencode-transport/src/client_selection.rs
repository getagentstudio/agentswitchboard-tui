//! The window's selected session, home choices and pending start.
use agentstudio_gateway_contract::{
    session_commands_ext_wire::{
        SessionCreateArguments,
        client::{AgentMode, AgentProgram, SessionCapabilities, StartOptions},
    },
    session_contract::{EndpointRef, SessionRef},
    session_list_wire::{ListedMachine, ListedSession, ListedWorkspace, SessionListReply},
};
use serde::Deserialize;
use serde_json::{Value, json};

// Use locality only when the gateway supplied the machine directory.
pub(crate) fn with_machine_labels(mut list: SessionListReply) -> SessionListReply {
    for row in &mut list.sessions {
        if row.machine_label.as_deref() == Some("this-mac") {
            row.machine_label = Some("this Mac".into());
        }
    }
    if let Some(machines) = &list.machines {
        for row in &mut list.sessions {
            if row.machine_label.is_none()
                && let Some(machine) = machines.iter().find(|m| m.machine_id == row.machine_id)
            {
                let label = machine
                    .label
                    .as_deref()
                    .filter(|name| {
                        !name.trim().is_empty()
                            && *name != machine.machine_id
                            && *name != "this-mac"
                    })
                    .unwrap_or(if machine.this_mac {
                        "this Mac"
                    } else {
                        "another Mac"
                    });
                row.machine_label = Some(label.to_owned());
            }
        }
    }
    list
}

pub(crate) enum CatalogNotice {
    OlderRouter(String),
    ChoicesUnavailable(String),
}

pub(crate) struct StartAttempt {
    pub request: SessionCreateArguments,
    pub created: Option<SessionRef>,
}

// The tab can outlive the POST. A failed tab must still return Home,
// but must no longer block a retry.
pub(crate) enum ProvisionalTab {
    Starting(String),
    // Home returned while the POST was still in flight.
    Returning(String),
    Failed(String),
}

#[derive(Default)]
pub(crate) struct ClientSelection {
    pub files: crate::prompt_files::FileState,
    pub machines: Option<Vec<ListedMachine>>,
    pub workspaces: Option<Vec<ListedWorkspace>>,
    pub last: Option<ListedSession>,
    pub workspace: Option<String>,
    pub folder: Option<String>,
    pub current: Option<(SessionRef, SessionCapabilities)>,
    pub mode: Option<(SessionRef, String)>,
    pub attempt: Option<StartAttempt>,
    pub alias: Option<(String, SessionRef)>,
    pub provisional: Option<ProvisionalTab>,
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
pub(crate) fn endpoint_program(endpoint: &EndpointRef) -> Option<AgentProgram> {
    match endpoint.endpoint_id.as_str() {
        "claude-local" => Some(AgentProgram::Claude),
        "cursor-local" => Some(AgentProgram::Cursor),
        "codex-local" => Some(AgentProgram::Codex),
        "antigravity-local" => Some(AgentProgram::Antigravity),
        _ => None,
    }
}

pub(crate) fn agent_label(agent: AgentProgram, modes: &[AgentMode], mode: &str) -> String {
    let name = program(agent).1;
    let label = if mode == "auto" {
        "Auto"
    } else {
        modes
            .iter()
            .find(|m| m.id == mode)
            .map_or(mode, |m| m.name.as_str())
    };
    let mut chars = label.chars();
    let first = chars
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_default();
    format!("{name} · {first}{}", chars.as_str())
}

/// Match a displayed choice against its source. Never parse the displayed words as a mode.
pub(crate) fn mode_id<'a>(
    label: &str,
    agent: AgentProgram,
    modes: &'a [AgentMode],
    current: Option<&'a str>,
) -> Option<&'a str> {
    let mut matches = modes
        .iter()
        .map(|m| m.id.as_str())
        .chain(
            ["auto"]
                .into_iter()
                .filter(|_| !modes.iter().any(|m| m.id == "auto")),
        )
        .chain(current.filter(|id| *id != "auto" && !modes.iter().any(|m| m.id == *id)))
        .filter(|id| agent_label(agent, modes, id) == label);
    let id = matches.next()?;
    matches.next().is_none().then_some(id)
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
        agent_label(
            caps.agent_program,
            &caps.modes,
            current.mode.as_deref().unwrap_or("auto"),
        ),
        json!({"providerID":id,"id":model,"variant":current.effort}),
    )
}
impl ClientSelection {
    pub fn leave_provisional_tab(&mut self) {
        self.provisional = match self.provisional.take() {
            Some(ProvisionalTab::Starting(id) | ProvisionalTab::Returning(id)) => {
                Some(ProvisionalTab::Returning(id))
            }
            Some(ProvisionalTab::Failed(_)) | None => None,
        };
    }
    pub fn pending_start(&self) -> Option<&str> {
        match &self.provisional {
            Some(ProvisionalTab::Starting(id) | ProvisionalTab::Returning(id)) => Some(id),
            Some(ProvisionalTab::Failed(_)) | None => None,
        }
    }
    pub fn finish_start_for(&mut self, target: &SessionRef) {
        if self
            .attempt
            .as_ref()
            .and_then(|start| start.created.as_ref())
            == Some(target)
        {
            self.attempt = None;
        }
    }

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

/// The destination of a Home submission, before a default folder is resolved.
#[derive(PartialEq, Eq)]
pub struct HomeTarget {
    pub(crate) machine: String,
    pub(crate) endpoint: EndpointRef,
    pub(crate) workspace: Option<String>,
    pub(crate) folder: Option<String>,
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
