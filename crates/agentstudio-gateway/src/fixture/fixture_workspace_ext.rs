//! Daily-use fixture. Creation and listing share one in-memory operation record.
//! Reads, observations and commands still go through the original fixture source.
use super::fixture_script::ClientScenario;
use super::fixture_session_source::{FIXTURE_SESSION_ID, FixtureSessionSource, fixture_target};
use crate::session::{
    session_source::SessionSourceError, session_workspace_ext::SessionWorkspaceExtSource,
};
use agentstudio_gateway_contract::{
    session_commands_ext_wire::{
        ClientTool, SessionAgentProgram, SessionCapabilities, SessionCreateArguments,
        SessionCreateRefusalReason, SessionCreateReply, client,
    },
    session_contract::SessionRef,
    session_list_wire::{ListedSession, SessionListReply, TitleFilter},
};
use futures_util::future::BoxFuture;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

const MACHINE: &str = "01938a3e-7c2d-7a11-8b22-334455667741";
const WORKSPACE: &str = "01938a3e-7c2d-7a11-8b22-334455667755";
const SECOND_WORKSPACE: &str = "01938a3e-7c2d-7a11-8b22-334455667756";
const SECOND: &str = "ses_fixture_second";
const ROOT: &str = "/workspace/demo";
const FILES: [&str; 4] = ["src/main.rs", "src/lib.rs", "README.md", "docs/guide.md"];

struct CreatedSession {
    args: SessionCreateArguments,
    target: SessionRef,
    central_session_id: String,
}

impl CreatedSession {
    fn reply(&self) -> SessionCreateReply {
        SessionCreateReply::Created {
            target: self.target.clone(),
            central_session_id: self.central_session_id.clone(),
            provider_endpoint: self.target.endpoint.clone(),
        }
    }
}

#[derive(Clone)]
pub struct FixtureWorkspaceExt {
    source: Arc<FixtureSessionSource>,
    clock: std::sync::Arc<dyn agentstudio_link_core::LinkClock>,
    settings: Arc<Mutex<BTreeMap<String, client::SessionChoices>>>,
    uploads: Arc<Mutex<fixture_uploads::Uploads>>,
    creates: Arc<Mutex<BTreeMap<String, CreatedSession>>>,
}

impl FixtureWorkspaceExt {
    pub fn new(
        source: Arc<FixtureSessionSource>,
        clock: std::sync::Arc<dyn agentstudio_link_core::LinkClock>,
    ) -> Result<Self, SessionSourceError> {
        source.enable_daily_driving();
        source.register_child(SECOND, clock.clone(), Some("Daily fixture assistant reply"))?;
        Ok(Self {
            source,
            clock,
            settings: Arc::default(),
            uploads: Arc::default(),
            creates: Arc::default(),
        })
    }

    fn start_workspaces(&self) -> Vec<&'static str> {
        if matches!(
            self.source.client_scenario,
            ClientScenario::OneWorkspace | ClientScenario::EmptyMachine
        ) {
            vec![WORKSPACE]
        } else {
            vec![WORKSPACE, SECOND_WORKSPACE]
        }
    }
    fn create(&self, args: SessionCreateArguments) -> SessionCreateReply {
        let refuse = |reason, detail: &str| SessionCreateReply::Refused {
            reason,
            detail: detail.to_owned(),
        };
        let Ok(mut operations) = self.creates.lock() else {
            return refuse(
                SessionCreateRefusalReason::CapabilityUnavailable,
                "Fixture is unavailable",
            );
        };
        if let Some(created) = operations.get(&args.operation_id) {
            return if created.args == args {
                created.reply()
            } else {
                refuse(
                    SessionCreateRefusalReason::OperationConflict,
                    "Operation already names another request",
                )
            };
        }
        if args.target_machine_id != MACHINE
            || args.endpoint != fixture_target().endpoint
            || args.agent_program != SessionAgentProgram::Claude
            || args.delegate
        {
            return refuse(
                SessionCreateRefusalReason::InvalidArguments,
                "Unknown fixture target",
            );
        }
        if self.source.client_scenario == ClientScenario::StartRefused {
            return refuse(SessionCreateRefusalReason::CreatorNotAllowed, "Refused");
        }
        if self.source.client_scenario == ClientScenario::AnswerLost && !operations.is_empty() {
            return refuse(
                SessionCreateRefusalReason::OperationConflict,
                "Changed operation",
            );
        }
        let target = SessionRef {
            endpoint: args.endpoint.clone(),
            session_id: format!("ses_daily_{}", args.operation_id),
        };
        if self
            .source
            .register_child(&target.session_id, self.clock.clone(), None)
            .is_err()
        {
            return refuse(
                SessionCreateRefusalReason::ExecutionFailed,
                "Could not register the fixture session",
            );
        }
        // The synthetic Central identity is stable across retries and independent of the caller's operation ID.
        let central_session_id = format!("01938a3e-7c2d-7a11-8b23-{:012x}", operations.len());
        let created = CreatedSession {
            args,
            target,
            central_session_id,
        };
        let reply = created.reply();
        operations.insert(created.args.operation_id.clone(), created);
        if self.source.client_scenario == ClientScenario::AnswerLost {
            return SessionCreateReply::NotKnown;
        }
        reply
    }

    fn catalog(&self, target: &SessionRef) -> Result<SessionCapabilities, SessionSourceError> {
        self.source.session_named(target)?;
        let creates = self
            .creates
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?;
        let args = creates
            .values()
            .find(|entry| entry.target == *target)
            .map(|c| &c.args);
        let agent = args.map_or_else(
            || match self.source.client_scenario {
                ClientScenario::Antigravity => SessionAgentProgram::Antigravity,
                ClientScenario::Codex => SessionAgentProgram::Codex,
                _ => SessionAgentProgram::Claude,
            },
            |a| a.agent_program,
        );
        let claude = agent == SessionAgentProgram::Claude;
        let efforts = || strings(["default", "low", "medium", "high", "xhigh", "max"]);
        let directory = args.map_or(ROOT, |a| a.working_directory.as_str());
        let current = self
            .settings
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?
            .get(&target.session_id)
            .cloned()
            .unwrap_or_else(|| client::SessionChoices {
                model: args.and_then(|a| a.model.clone()).or_else(|| {
                    Some(
                        if target.session_id == SECOND {
                            "gpt-5"
                        } else {
                            "claude-sonnet-4"
                        }
                        .into(),
                    )
                }),
                mode: Some(args.map_or("code", |a| a.mode.as_str()).into()),
                effort: args
                    .and_then(|a| a.effort.clone())
                    .or_else(|| claude.then(|| "default".into())),
            });
        let supported = client::ActionAvailability::Yes(client::Confirmed);
        Ok(SessionCapabilities {
            agent_program: match agent {
                SessionAgentProgram::Claude => client::AgentProgram::Claude,
                SessionAgentProgram::Cursor => client::AgentProgram::Cursor,
                SessionAgentProgram::Antigravity => client::AgentProgram::Antigravity,
                SessionAgentProgram::Codex => client::AgentProgram::Codex,
            },
            agent_version: Some("daily-fixture".into()),
            working_directory: Some(directory.into()),
            state: client::AgentLoadState::Loaded,
            current,
            models: vec![
                client::AgentModel {
                    id: "claude-sonnet-4".into(),
                    name: "Sonnet 4".into(),
                    efforts: if claude {
                        efforts()
                    } else {
                        strings(["low", "medium", "high"])
                    },
                },
                client::AgentModel {
                    id: "gpt-5".into(),
                    name: "GPT 5".into(),
                    efforts: if claude {
                        efforts()
                    } else {
                        strings(["medium", "high"])
                    },
                },
            ],
            modes: ["code", "plan", "ask"]
                .into_iter()
                .map(|id| client::AgentMode {
                    id: id.into(),
                    name: id.into(),
                })
                .collect(),
            skills: ["code-review", "security-audit"]
                .into_iter()
                .map(|name| client::AgentSkill {
                    name: name.into(),
                    description: name.into(),
                })
                .collect(),
            commands: ["review-diff", "summarize-changes"]
                .into_iter()
                .map(|name| client::AgentCommand {
                    name: name.into(),
                    description: name.into(),
                    input_hint: None,
                })
                .collect(),
            skills_note: None,
            attachments: client::AttachmentLimits {
                media_types: {
                    let mut types = strings(["image/png", "image/jpeg", "image/webp", "image/gif"]);
                    if agent == SessionAgentProgram::Antigravity {
                        types.push("application/pdf".into());
                    }
                    types
                },
                max_bytes: switchboard_session_payloads::session_client::MAX_ATTACHMENT_BYTES,
                max_count: 32,
                measured: false,
            },
            can: client::SessionActions {
                change_settings: supported,
                fork: supported,
                compact: supported,
                find_files: supported,
                attach: supported,
            },
        })
    }
    fn answer_client(&self, tool: ClientTool) -> Result<serde_json::Value, SessionSourceError> {
        use ClientTool as T;
        use serde_json::json;
        if self.source.client_scenario == ClientScenario::Legacy {
            return Ok(json!({"kind":"olderRouter"}));
        }
        if self.source.client_scenario == ClientScenario::CodexNoLog && tool.target().is_some() {
            eprintln!("fixture-no-log client tool");
            return Ok(json!({"kind":"refused"}));
        }
        let reply = match tool {
            T::SessionCapabilities { target } => {
                let mut caps = self.catalog(&target)?;
                match self.source.client_scenario {
                    ClientScenario::UploadNotLoaded => {
                        caps.state = client::AgentLoadState::NotLoaded;
                        caps.can.attach =
                            client::ActionAvailability::No(client::ActionReason::NotLoaded);
                    }
                    ClientScenario::AttachmentRefused => {
                        caps.can.attach =
                            client::ActionAvailability::No(client::ActionReason::AgentCannot)
                    }
                    _ => {}
                }
                if self.source.client_scenario == ClientScenario::Codex {
                    caps.state = client::AgentLoadState::NotLoaded;
                    caps.attachments.media_types.clear();
                    caps.models.clear();
                    caps.modes.clear();
                    caps.skills.clear();
                    caps.commands.clear();
                    caps.working_directory = None;
                    caps.current = client::SessionChoices::default();
                    let blocked =
                        client::ActionAvailability::No(client::ActionReason::RouterNotConnected);
                    caps.can = client::SessionActions {
                        change_settings: blocked,
                        fork: blocked,
                        compact: blocked,
                        attach: blocked,
                        find_files: blocked,
                    };
                }
                json!(caps)
            }
            T::SessionStartOptions {
                workspace_id,
                endpoint,
            } => {
                if endpoint != fixture_target().endpoint
                    || !matches!(workspace_id.as_str(), WORKSPACE | SECOND_WORKSPACE)
                {
                    return Err(SessionSourceError::Denied);
                }
                let caps = self.catalog(&fixture_target())?;
                json!(client::StartOptions {
                    agents: vec![client::StartAgent {
                        agent_program: caps.agent_program,
                        endpoint: client::AgentEndpoint {
                            service_id: endpoint.service_id,
                            endpoint_id: endpoint.endpoint_id
                        },
                        modes: caps.modes,
                        models: caps.models,
                        catalogue: client::Catalogue::LastSeen
                    }],
                    folders: strings([ROOT, "/workspace/second"]),
                    folders_truncated: false
                })
            }
            T::SessionSettingsChange {
                target,
                model,
                mode,
                effort,
            } => {
                let caps = self.catalog(&target)?;
                let mut current = caps.current;
                let mut applied = client::SessionChoices::default();
                let mut refused = None;
                for (setting, value) in [
                    (client::ClientSetting::Model, model),
                    (client::ClientSetting::Effort, effort),
                    (client::ClientSetting::Mode, mode),
                ] {
                    let Some(value) = value else { continue };
                    let offered = match setting {
                        client::ClientSetting::Model => caps.models.iter().any(|m| m.id == value),
                        client::ClientSetting::Mode => {
                            value == "auto" || caps.modes.iter().any(|m| m.id == value)
                        }
                        client::ClientSetting::Effort => caps.models.iter().any(|m| {
                            current.model.as_ref() == Some(&m.id) && m.efforts.contains(&value)
                        }),
                    };
                    if !offered || self.source.client_scenario == ClientScenario::SettingRefused {
                        refused = Some(client::SettingRefusal {
                            setting,
                            reason: client::SettingReason::NotOffered,
                            detail: String::new(),
                        });
                        break;
                    }
                    match setting {
                        client::ClientSetting::Model => {
                            current.model = Some(value.clone());
                            applied.model = Some(value);
                        }
                        client::ClientSetting::Mode => {
                            current.mode = Some(value.clone());
                            applied.mode = Some(value);
                        }
                        client::ClientSetting::Effort => {
                            current.effort = Some(value.clone());
                            applied.effort = Some(value);
                        }
                    }
                }
                self.settings
                    .lock()
                    .map_err(|_| SessionSourceError::Unavailable)?
                    .insert(target.session_id, current.clone());
                json!(client::SettingsChange {
                    current,
                    applied,
                    refused
                })
            }
            T::SessionFilesFind {
                target,
                query,
                kind,
                limit,
            } => {
                self.source.session_named(&target)?;
                let query = query.to_ascii_lowercase();
                let files = FILES
                    .into_iter()
                    .map(|path| (path, client::FileFilter::File));
                let folders = ["src", "docs"]
                    .into_iter()
                    .map(|path| (path, client::FileFilter::Directory));
                let mut results = folders.chain(files).filter(|(path, entry_kind)| {
                    (kind == client::FileFilter::Any || kind == *entry_kind)
                        && if query.is_empty() {
                            !path.contains('/')
                        } else {
                            path.to_ascii_lowercase().contains(&query)
                        }
                });
                let entries = results
                    .by_ref()
                    .take(usize::from(limit))
                    .map(|(path, entry_kind)| json!({"path":path,"kind":entry_kind}))
                    .collect::<Vec<_>>();
                json!({"entries":entries,"truncated":results.next().is_some()})
            }
            upload => {
                let mut stages = self
                    .uploads
                    .lock()
                    .map_err(|_| SessionSourceError::Unavailable)?;
                if matches!(&upload, T::SessionAttachmentAppend { .. })
                    && self.source.client_scenario == ClientScenario::UploadCutOff
                {
                    return Err(SessionSourceError::Unavailable);
                }
                let finalizing = matches!(&upload, T::SessionAttachmentFinalize { .. });
                let reply = stages.answer(upload, self.clock.now_unix_ms())?;
                if finalizing
                    && let Some(id) = reply
                        .get("attachmentId")
                        .and_then(serde_json::Value::as_str)
                    && let Some((target, metadata)) = stages.metadata(id)
                {
                    self.source
                        .session_named(target)?
                        .remember_attachment(id, metadata)?;
                    if self.source.client_scenario == ClientScenario::LostFinalize {
                        return Err(SessionSourceError::Unavailable);
                    }
                }
                reply
            }
        };
        Ok(reply)
    }
}
mod fixture_uploads;
fn strings<const N: usize>(values: [&str; N]) -> Vec<String> {
    values.into_iter().map(str::to_owned).collect()
}

impl SessionWorkspaceExtSource for FixtureWorkspaceExt {
    fn start_machine(&self) -> Option<workspace_ids::MachineId> {
        MACHINE.parse().ok()
    }
    fn admits_workspace(&self, machine: &workspace_ids::MachineId, workspace: &str) -> bool {
        machine.to_string() == MACHINE && self.start_workspaces().contains(&workspace)
    }
    fn create_session(
        &self,
        args: SessionCreateArguments,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, SessionCreateReply> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return SessionCreateReply::Refused {
                    reason: SessionCreateRefusalReason::CapabilityUnavailable,
                    detail: "Cancelled".into(),
                };
            }
            self.create(args)
        })
    }

    fn client_tool(
        &self,
        tool: ClientTool,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<serde_json::Value, SessionSourceError>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(SessionSourceError::Unavailable);
            }
            if self.source.client_scenario == ClientScenario::UploadPaused
                && matches!(&tool, ClientTool::SessionAttachmentAppend { .. })
            {
                cancel.cancelled().await;
                return Err(SessionSourceError::Unavailable);
            }
            self.answer_client(tool)
        })
    }
}
impl FixtureWorkspaceExt {
    pub fn list_sessions(&self, filter: Option<&TitleFilter>) -> SessionListReply {
        let row = |id: &str, title: &str, workspace_id| ListedSession {
            session_state: self
                .source
                .session_named(&SessionRef {
                    endpoint: fixture_target().endpoint,
                    session_id: id.into(),
                })
                .is_ok_and(|session| session.archived())
                .then(|| "ended".to_owned()),
            registered_at_ms: None,
            machine_label: None,
            machine_id: MACHINE.into(),
            session_id: id.into(),
            title: title.into(),
            endpoint: Some(self.source.listed_target().endpoint),
            workspace_id,
        };
        let mut sessions = if self.source.client_scenario == ClientScenario::EmptyMachine {
            Vec::new()
        } else {
            vec![
                row(
                    FIXTURE_SESSION_ID,
                    &self.source.daily_title(),
                    Some(WORKSPACE.into()),
                ),
                row(
                    SECOND,
                    "Second daily session",
                    Some(
                        if self.source.client_scenario == ClientScenario::OneWorkspace {
                            WORKSPACE
                        } else {
                            SECOND_WORKSPACE
                        }
                        .into(),
                    ),
                ),
            ]
        };
        let created = self
            .creates
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        sessions.extend(created.values().map(|entry| {
            row(
                &entry.target.session_id,
                "Created daily session",
                entry.args.workspace_id.clone(),
            )
        }));
        if let Ok(second) = self.source.session_named(&SessionRef {
            endpoint: fixture_target().endpoint,
            session_id: SECOND.into(),
        }) {
            sessions.extend(second.fork_ids().iter().map(|id| {
                row(
                    id,
                    "Fork of second daily session",
                    Some(SECOND_WORKSPACE.into()),
                )
            }));
        }
        if let Some(filter) = filter {
            sessions.retain(|entry| entry.title.contains(filter.as_str()));
        }
        use agentstudio_gateway_contract::session_list_wire::{ListedMachine, ListedWorkspace};
        let workspaces = self.start_workspaces();
        SessionListReply {
            machines: Some(vec![ListedMachine {
                machine_id: MACHINE.into(),
                label: None,
                endpoints: vec![self.source.listed_target().endpoint],
                this_mac: self.source.client_scenario == ClientScenario::BackgroundTabs,
                reachable: true,
            }]),
            workspaces: Some(
                workspaces
                    .into_iter()
                    .map(|id| ListedWorkspace {
                        machine_id: Some(MACHINE.into()),
                        workspace_id: id.into(),
                        name: None,
                    })
                    .collect(),
            ),
            sessions,
            partial: false,
            workspace_filter_applied: None,
        }
    }
}

#[cfg(test)]
#[path = "fixture_workspace_ext_test.rs"]
mod tests;
