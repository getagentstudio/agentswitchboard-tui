//! The window's selected session, home choices and pending start.
use agentstudio_gateway_contract::{
    session_commands_ext_wire::{
        SessionCreateArguments,
        client::{AgentMode, AgentModel, AgentProgram, SessionCapabilities, StartOptions},
    },
    session_contract::{EndpointRef, SessionRef},
    session_list_wire::{ListedMachine, ListedSession, ListedWorkspace, SessionListReply},
};
use agstui_driving_core::session_choices::{
    ChoicesUnavailableReason as CatalogNotice, SessionChoices, SessionChoicesEvent as Event,
    SessionChoicesState as State,
};
use agstui_projection::router_reason_words as words;
use serde::Deserialize;
use serde_json::{Value, json};

// A legacy row's "this-mac" sentinel is not proof of locality.
pub(crate) fn machine_name(machine: Option<&ListedMachine>, row: Option<&ListedSession>) -> String {
    if machine.is_some_and(|entry| entry.this_mac) {
        return "this Mac".into();
    }
    let id = machine
        .map(|m| m.machine_id.as_str())
        .or_else(|| row.map(|r| r.machine_id.as_str()));
    [
        row.and_then(|r| r.machine_label.as_deref()),
        machine.and_then(|m| m.label.as_deref()),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .find(|name| {
        !matches!(*name, "" | "this Mac" | "this-mac" | "another Mac") && Some(*name) != id
    })
    .unwrap_or("another Mac")
    .to_owned()
}

pub(crate) fn with_machine_labels(mut list: SessionListReply) -> SessionListReply {
    for row in &mut list.sessions {
        let machine = list
            .machines
            .as_ref()
            .and_then(|all| all.iter().find(|m| m.machine_id == row.machine_id));
        row.machine_label = Some(machine_name(machine, Some(row)));
    }
    list
}

pub(crate) fn codex_disconnected(caps: &SessionCapabilities) -> bool {
    use agentstudio_gateway_contract::session_commands_ext_wire::client::{
        ActionAvailability, ActionReason,
    };
    let can = &caps.can;
    caps.agent_program == AgentProgram::Codex
        && [
            can.change_settings,
            can.find_files,
            can.compact,
            can.fork,
            can.attach,
        ]
        .contains(&ActionAvailability::No(ActionReason::RouterNotConnected))
}

pub(crate) struct HomeCatalogNotice(pub String);

/// Identifies the session read which still owns an endpoint's fallback reply.
pub(crate) struct FallbackRequest {
    pub machine: String,
    pub workspace: String,
    pub program: AgentProgram,
    pub generation: std::sync::Arc<tokio::sync::Mutex<()>>,
}

#[derive(Clone)]
pub(crate) struct ChoiceCatalog {
    pub modes: Vec<AgentMode>,
    pub models: Vec<AgentModel>,
}

pub(crate) fn default_model(models: &[AgentModel]) -> AgentModel {
    // Without an explicit model the agent chooses. Offer only efforts
    // shared by every listed model for this unbound choice.
    let efforts = models
        .first()
        .map(|first| {
            first
                .efforts
                .iter()
                .filter(|e| models.iter().all(|model| model.efforts.contains(e)))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    AgentModel {
        id: "default".into(),
        name: "Default".into(),
        efforts,
    }
}

// A versioned report need not be a selectable alias. Preserve the provider's
// explicit default, or use the same shared efforts as a synthetic default.
pub(crate) fn reported_model_offered_efforts(models: &[AgentModel]) -> Vec<String> {
    models
        .iter()
        .find(|model| model.id == "default")
        .map_or_else(
            || default_model(models).efforts,
            |model| model.efforts.clone(),
        )
}

pub(crate) fn offered_efforts_for_reported_model(
    models: &[AgentModel],
    current: &agentstudio_gateway_contract::session_commands_ext_wire::client::SessionChoices,
) -> Vec<String> {
    let mut efforts = reported_model_offered_efforts(models);
    if let Some(active) = &current.effort
        && !active.is_empty()
        && !efforts.contains(active)
    {
        efforts.push(active.clone());
    }
    efforts
}

impl ChoiceCatalog {
    pub(crate) fn install(self, caps: &mut SessionCapabilities) {
        caps.models = self.models;
        caps.modes = self.modes;
        Self::ensure_default(caps);
    }

    pub(crate) fn ensure_default(caps: &mut SessionCapabilities) {
        if matches!(caps.current.model.as_deref(), None | Some("" | "default"))
            && !caps.models.is_empty()
            && !caps.models.iter().any(|model| model.id == "default")
        {
            caps.models.insert(0, default_model(&caps.models));
        }
    }
}

pub(crate) struct StartAttempt {
    pub request: SessionCreateArguments,
    pub created: Option<SessionRef>,
    /// The host echoes the original labels and model after a successful Home POST.
    pub setup_echo: Option<StartInput>,
}

// The tab can outlive the POST. A failed tab must still return Home,
// but must no longer block a retry.
pub(crate) enum ProvisionalTab {
    Starting(String),
    // Home returned while the POST was still in flight.
    Returning(String),
    Failed(String),
    // Only the first, already accepted prompt's UI notices. Never retain a command.
    AwaitingEvents([bytes::Bytes; 2]),
}

#[derive(Default)]
pub(crate) struct ClientSelection {
    /// The page and the editor share the initial probe for a listed Codex endpoint.
    pub codex_probe: std::sync::Arc<tokio::sync::OnceCell<()>>,
    pub files: crate::prompt_files::FileState,
    pub mention_search: Option<tokio::sync::oneshot::Sender<()>>,
    pub mention_slot: std::sync::Arc<tokio::sync::Mutex<()>>,
    pub machines: Option<Vec<ListedMachine>>,
    pub workspaces: Option<Vec<ListedWorkspace>>,
    pub last: Option<ListedSession>,
    pub workspace: Option<String>,
    pub folder: Option<String>,
    pub last_home_directory: Option<String>,
    pub project_read: u64,
    pub projects: Option<crate::session_folder::ProjectList>,
    /// Cached choices can still be displayed after a failed read. Only a successful
    /// complete catalog can rule out a typed name.
    pub slash_complete: bool,
    pub local_commands: std::collections::BTreeSet<String>,
    pub current: Option<(SessionRef, SessionCapabilities)>,
    pub home_choices: std::collections::HashMap<String, crate::model_draft::HomeChoice>,
    pub model: crate::model_draft::ModelDraft,
    pub choices_read: std::sync::Arc<tokio::sync::Mutex<()>>,
    pub effort: crate::effort_draft::EffortDraft,
    /// Explicit picker or cycle input for the focused chat.
    pub mode: Option<(SessionRef, String)>,
    pub last_known: std::collections::HashMap<SessionRef, String>,
    pub choices: SessionChoices,
    pub choices_retry: Option<tokio::task::JoinHandle<()>>,
    // The wire enum has no Hash implementation. program().0 is its stable provider ID.
    fallback:
        std::collections::HashMap<String, std::collections::HashMap<&'static str, ChoiceCatalog>>,
    pub stopped_request: Option<SessionRef>,
    pub confirmations: std::collections::HashMap<SessionRef, crate::mode_change::Confirmation>,
    pub change: Option<crate::mode_change::PendingChange>,
    pub restore_selection: Option<SessionRef>,
    pub attempt: Option<StartAttempt>,
    pub alias: Option<(String, SessionRef)>,
    /// OpenCode serializes submissions. A prompt already queued behind the
    /// first can still carry the old editor ID after its tab was replaced.
    pub admission_alias: Option<(String, SessionRef)>,
    pub provisional: Option<ProvisionalTab>,
    pub home: Option<HomeCatalog>,
    pub home_notice: Option<HomeCatalogNotice>,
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
            .map_or("Current mode", |m| m.name.as_str())
    };
    let mut chars = label.chars();
    let first = chars
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_default();
    let label = format!("{name} · {first}{}", chars.as_str());
    if needs_approval(agent, mode) {
        format!("{label} (needs owner approval)")
    } else {
        label
    }
}

pub(crate) fn needs_approval(agent: AgentProgram, mode: &str) -> bool {
    agent == AgentProgram::Claude && mode == "bypassPermissions"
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
    let model = current
        .model
        .as_deref()
        .filter(|id| !id.is_empty())
        .unwrap_or("default");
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
    pub(crate) fn reset_choices(&mut self) {
        if let Some(retry) = self.choices_retry.take() {
            retry.abort();
        }
        self.choices.apply(Event::FocusChanged);
    }
    pub(crate) fn remember_catalog(
        &mut self,
        machine: &str,
        agent: AgentProgram,
        modes: &[AgentMode],
        models: &[AgentModel],
    ) {
        if !modes.is_empty() || !models.is_empty() {
            self.fallback.entry(machine.to_owned()).or_default().insert(
                program(agent).0,
                ChoiceCatalog {
                    modes: modes.to_vec(),
                    models: models.to_vec(),
                },
            );
        }
    }
    pub(crate) fn remember_options(&mut self, machine: &str, options: &StartOptions) {
        for agent in &options.agents {
            self.remember_catalog(machine, agent.agent_program, &agent.modes, &agent.models);
        }
    }
    pub(crate) fn fallback_catalog(
        &self,
        machine: &str,
        agent: AgentProgram,
    ) -> Option<&ChoiceCatalog> {
        self.fallback.get(machine)?.get(program(agent).0)
    }
    pub(crate) fn stale_report(&self) -> bool {
        self.choices.state() == State::StaleRetained
            || (matches!(
                self.choices.state(),
                State::Loaded | State::NotLoadedFallback
            ) && self.current.as_ref().is_some_and(|(target, caps)| {
                self.last_known.contains_key(target)
                    && matches!(caps.current.model.as_deref(), None | Some("" | "default"))
            }))
    }
    pub(crate) fn older_notice(&self) -> Option<String> {
        match self.choices.state() {
            State::Unavailable(CatalogNotice::OlderGateway) => Some(words::RESTART_GATEWAY.into()),
            State::Unavailable(CatalogNotice::OlderRouter) => {
                let row = self.last.as_ref();
                let machine = row.and_then(|row| {
                    self.machines
                        .as_ref()?
                        .iter()
                        .find(|m| m.machine_id == row.machine_id)
                });
                Some(words::older(&machine_name(machine, row)))
            }
            _ => None,
        }
    }
    pub(crate) fn focused_notice(&self) -> Option<String> {
        let State::Unavailable(reason) = self.choices.state() else {
            return None;
        };
        Some(match reason {
            CatalogNotice::OlderGateway | CatalogNotice::OlderRouter => return self.older_notice(),
            CatalogNotice::CodexDisconnected => words::CODEX_DISCONNECTED.into(),
            CatalogNotice::Refused => words::CHOICES_REFUSED.into(),
            CatalogNotice::ReadFailed => words::CHOICES_READ_FAILED.into(),
            CatalogNotice::NoCatalogue => {
                use agentstudio_gateway_contract::session_commands_ext_wire::client::ActionReason;
                words::action(
                    ActionReason::NoCatalogue,
                    program(self.current.as_ref()?.1.agent_program).1,
                )
            }
        })
    }

    pub(crate) fn send_block(&self, target: &SessionRef) -> Option<&'static str> {
        (self.listed_codex(target)
            && matches!(
                self.choices.state(),
                State::Unavailable(CatalogNotice::CodexDisconnected)
            ))
        .then_some(agstui_projection::router_reason_words::CODEX_DISCONNECTED)
    }

    pub(crate) fn awaiting_codex(&self, target: &SessionRef) -> bool {
        self.current.is_none()
            && !matches!(self.choices.state(), State::Unavailable(_))
            && self.listed_codex(target)
    }

    pub(crate) fn listed_codex(&self, target: &SessionRef) -> bool {
        endpoint_program(&target.endpoint) == Some(AgentProgram::Codex)
            && self.last.as_ref().is_some_and(|row| {
                row.session_id == target.session_id
                    && row.endpoint.as_ref() == Some(&target.endpoint)
            })
    }

    pub(crate) fn reachable_codex(&self, target: &SessionRef) -> bool {
        self.listed_codex(target)
            && self.last.as_ref().is_some_and(|row| {
                self.machines.as_ref().is_some_and(|all| {
                    all.iter()
                        .any(|m| m.machine_id == row.machine_id && m.reachable)
                })
            })
    }

    pub fn leave_provisional_tab(&mut self) {
        self.provisional = match self.provisional.take() {
            Some(ProvisionalTab::Starting(id) | ProvisionalTab::Returning(id)) => {
                Some(ProvisionalTab::Returning(id))
            }
            Some(ProvisionalTab::Failed(_) | ProvisionalTab::AwaitingEvents(_)) | None => None,
        };
    }
    pub fn pending_start(&self) -> Option<&str> {
        match &self.provisional {
            Some(ProvisionalTab::Starting(id) | ProvisionalTab::Returning(id)) => Some(id),
            Some(ProvisionalTab::Failed(_) | ProvisionalTab::AwaitingEvents(_)) | None => None,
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
            let (agent, model) = if self.stale_report() && self.last_known.contains_key(target) {
                let (provider, name) = program(caps.agent_program);
                (name.into(), json!({"providerID":provider,"id":"default"}))
            } else {
                selection(caps)
            };
            if let Some(fields) = info.as_object_mut() {
                fields.insert("agent".into(), agent.into());
                fields.insert("model".into(), model);
                if let Some(folder) = caps
                    .working_directory
                    .as_deref()
                    .filter(|s| s.starts_with('/'))
                {
                    fields.insert("location".into(), json!({"directory":folder}));
                }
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
    pub first_folder: Option<String>,
    pub machine: String,
    pub endpoint: EndpointRef,
    pub workspace: String,
    pub result: std::sync::Arc<tokio::sync::OnceCell<Result<StartOptions, String>>>,
}

/// The destination shown on Home, including defaults already resolved.
#[derive(PartialEq, Eq)]
pub struct HomeTarget {
    pub(crate) origin: Option<String>,
    pub(crate) chosen_workspace: Option<String>,
    pub(crate) chosen_folder: Option<String>,
    pub(crate) machine: String,
    pub(crate) endpoint: EndpointRef,
    pub(crate) workspace: Option<String>,
    pub(crate) folder: Option<String>,
}

impl HomeTarget {
    pub fn chosen_another(&self, now: &Self) -> bool {
        self.origin != now.origin
            || self.chosen_workspace != now.chosen_workspace
            || self.chosen_folder != now.chosen_folder
    }

    pub fn permits(&self, now: &Self) -> bool {
        self.machine == now.machine
            && self
                .workspace
                .as_ref()
                .is_none_or(|id| Some(id) == now.workspace.as_ref())
            && self
                .folder
                .as_ref()
                .is_none_or(|path| Some(path) == now.folder.as_ref())
    }
}

pub(crate) struct Home {
    pub local: bool,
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

impl crate::SwitchboardTransport {
    pub fn picker_details(&self, row: &ListedSession) -> PickerDetails {
        let state = self.lock();
        let selection = &state.selection;
        let target = row.endpoint.clone().map(|endpoint| SessionRef {
            endpoint,
            session_id: row.session_id.clone(),
        });
        let machine = selection
            .machines
            .as_ref()
            .and_then(|all| all.iter().find(|m| m.machine_id == row.machine_id));
        let workspace = selection.workspaces.iter().flatten().find(|w| {
            Some(&w.workspace_id) == row.workspace_id.as_ref()
                && w.machine_id.as_ref().is_none_or(|id| id == &row.machine_id)
        });
        PickerDetails {
            machine: machine.and_then(|m| m.label.clone()),
            local: machine.is_some_and(|m| m.this_mac),
            workspace: workspace.and_then(|w| w.name.clone()),
            folder: selection
                .current
                .as_ref()
                .filter(|(id, _)| Some(id) == target.as_ref())
                .and_then(|(_, caps)| caps.working_directory.clone()),
            closed: target.as_ref().is_some_and(|id| state.is_closed(id)),
            archived: target.as_ref().is_some_and(|id| state.is_archived(id)),
        }
    }
}

#[derive(Default)]
pub struct PickerDetails {
    pub machine: Option<String>,
    pub local: bool,
    pub workspace: Option<String>,
    pub folder: Option<String>,
    pub closed: bool,
    pub archived: bool,
}
