//! Daily-use fixture. Creation and listing share one in-memory operation record.
//! Reads, observations and commands still go through the original fixture source.
use super::fixture_session_source::{FIXTURE_SESSION_ID, FixtureSessionSource, fixture_target};
use crate::session::{
    session_source::SessionSourceError, session_workspace_ext::SessionWorkspaceExtSource,
};
use agentstudio_gateway_contract::{
    session_commands_ext_wire::{
        SessionAgentProgram, SessionCapabilities, SessionCapabilitiesArguments,
        SessionCapabilitiesReply, SessionCreateAccess, SessionCreateArguments,
        SessionCreateRefusalReason, SessionCreateReply, SessionCreateTarget, SessionFsEntry,
        SessionFsEntryType, SessionFsFindArguments, SessionFsFindReply, SessionFsRefusalReason,
        SessionModel, SessionSizeBounds,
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
            creates: Arc::default(),
        })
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
        reply
    }

    fn catalog(&self, target: &SessionRef) -> Option<SessionCapabilities> {
        self.source.session_named(target).ok()?;
        let operations = self.creates.lock().ok()?;
        let args = operations
            .values()
            .find(|item| item.target == *target)
            .map(|item| &item.args);
        let second = target.session_id == SECOND;
        let workspace_id = match args {
            Some(args) => args.workspace_id.clone(),
            None => Some(if second { SECOND_WORKSPACE } else { WORKSPACE }.to_owned()),
        };
        let directory = args.map_or(ROOT, |args| &args.working_directory);
        let agent_program = SessionAgentProgram::Claude;
        Some(SessionCapabilities {
            agent_name: "Claude".into(),
            agent_version: "daily-fixture".into(),
            agent_program,
            remote_working_directory: directory.into(),
            create_target: Some(SessionCreateTarget {
                target_machine_id: MACHINE.into(),
                endpoint: target.endpoint.clone(),
                workspace_id,
                agent_program,
                default_working_directory: directory.into(),
                default_mode: "code".into(),
                default_access: SessionCreateAccess::WriteRestricted,
            }),
            supports_create: true,
            supports_effort_in_prompt: true,
            supports_skills: true,
            supports_slash_commands: true,
            supports_file_search: true,
            supports_attachments: true,
            supports_structured_staging: true,
            current_model: Some(
                args.and_then(|args| args.model.clone())
                    .unwrap_or_else(|| if second { "gpt-5" } else { "claude-sonnet-4" }.into()),
            ),
            current_mode: Some(args.map_or("code", |args| &args.mode).to_owned()),
            models: vec![
                SessionModel {
                    id: "claude-sonnet-4".into(),
                    efforts: strings(["low", "medium", "high"]),
                },
                SessionModel {
                    id: "gpt-5".into(),
                    efforts: strings(["medium", "high"]),
                },
            ],
            modes: strings(["code", "plan", "ask"]),
            skills: strings(["code-review", "security-audit"]),
            commands: strings(["review-diff", "summarize-changes"]),
            size_bounds: Some(SessionSizeBounds {
                max_prompt_bytes: 4_194_304,
                max_attachment_bytes: 3_000_000,
                max_parts: 32,
                allowed_media_types: strings([
                    "image/png",
                    "image/jpeg",
                    "image/webp",
                    "image/gif",
                    "application/pdf",
                ]),
                measured: false,
            }),
        })
    }
}

fn strings<const N: usize>(values: [&str; N]) -> Vec<String> {
    values.into_iter().map(str::to_owned).collect()
}

impl SessionWorkspaceExtSource for FixtureWorkspaceExt {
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

    fn capabilities(
        &self,
        args: SessionCapabilitiesArguments,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, SessionCapabilitiesReply> {
        Box::pin(async move {
            if !cancel.is_cancelled()
                && let Some(capabilities) = self.catalog(&args.target)
            {
                return SessionCapabilitiesReply::Ready {
                    capabilities: Box::new(capabilities),
                };
            }
            SessionCapabilitiesReply::Unavailable {
                reason: "Fixture session unavailable".into(),
            }
        })
    }

    fn fs_find(
        &self,
        args: SessionFsFindArguments,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, SessionFsFindReply> {
        Box::pin(async move {
            if cancel.is_cancelled() || self.source.session_named(&args.target).is_err() {
                return SessionFsFindReply::Refused {
                    reason: SessionFsRefusalReason::CapabilityUnavailable,
                    detail: "Fixture session unavailable".into(),
                };
            }
            let query = args.query.to_ascii_lowercase();
            let mut matches = FILES.into_iter().filter(|path| {
                args.entry_type != Some(SessionFsEntryType::Directory)
                    && path.to_ascii_lowercase().contains(&query)
            });
            let entries = matches
                .by_ref()
                .take(args.limit as usize)
                .map(|path| SessionFsEntry {
                    path: path.into(),
                    entry_type: SessionFsEntryType::File,
                })
                .collect();
            SessionFsFindReply::Ready {
                entries,
                truncated: matches.next().is_some(),
            }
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
            endpoint: Some(fixture_target().endpoint),
            workspace_id,
        };
        let mut sessions = vec![
            row(
                FIXTURE_SESSION_ID,
                &self.source.daily_title(),
                Some(WORKSPACE.into()),
            ),
            row(
                SECOND,
                "Second daily session",
                Some(SECOND_WORKSPACE.into()),
            ),
        ];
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
        SessionListReply {
            sessions,
            partial: false,
            workspace_filter_applied: None,
        }
    }
}

#[cfg(test)]
#[path = "fixture_workspace_ext_test.rs"]
mod tests;
