use super::{
    ClientScenario, FIXTURE_SESSION_ID, FixtureWorkspaceExt, ListedSession, MACHINE, SECOND,
    SECOND_WORKSPACE, SessionListReply, SessionRef, TitleFilter, WORKSPACE, fixture_target,
};
impl FixtureWorkspaceExt {
    pub fn list_sessions(&self, filter: Option<&TitleFilter>) -> SessionListReply {
        if self.source.client_scenario == ClientScenario::Gate0Showcase {
            return self.showcase(filter);
        }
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
        if let Ok(sides) = self.sides.lock() {
            sessions.extend(
                sides
                    .kept()
                    .map(|(id, workspace)| row(id, "Kept side chat", Some(workspace.into()))),
            );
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

const REMOTE: &str = "01938a3e-7c2d-7a11-8b22-334455667742";
const REMOTE_SERVICE: &str = "00000000-0000-4000-8000-000000000002";

impl FixtureWorkspaceExt {
    fn showcase(&self, filter: Option<&TitleFilter>) -> SessionListReply {
        use agentstudio_gateway_contract::session_list_wire::{ListedMachine, ListedWorkspace};
        let now = self.clock.now_unix_ms();
        let mut sessions = Vec::new();
        let mut machines = Vec::new();
        let mut workspaces = Vec::new();
        for (machine, label, local, workspace, name) in [
            (MACHINE, "workstation", true, WORKSPACE, "Switchboard"),
            (REMOTE, "studio-mac", false, SECOND_WORKSPACE, "Garden"),
        ] {
            let mut endpoints = Vec::new();
            for &(id, title, harness, minutes, remote, ended) in SHOWCASE {
                if remote == local {
                    continue;
                }
                let mut endpoint = fixture_target().endpoint;
                endpoint.endpoint_id = harness.into();
                if remote {
                    endpoint.service_id = REMOTE_SERVICE.into();
                }
                if !endpoints.contains(&endpoint) {
                    endpoints.push(endpoint.clone());
                }
                if filter.is_some_and(|f| !title.contains(f.as_str())) {
                    continue;
                }
                sessions.push(ListedSession {
                    session_id: id.into(),
                    machine_id: machine.into(),
                    title: title.into(),
                    machine_label: Some(label.into()),
                    endpoint: Some(endpoint),
                    workspace_id: Some(workspace.into()),
                    session_state: Some(if ended { "ended" } else { "active" }.into()),
                    registered_at_ms: now.checked_sub(minutes * 60_000),
                });
            }
            machines.push(ListedMachine {
                machine_id: machine.into(),
                label: Some(label.into()),
                this_mac: local,
                reachable: true,
                endpoints,
            });
            workspaces.push(ListedWorkspace {
                machine_id: Some(machine.into()),
                workspace_id: workspace.into(),
                name: Some(name.into()),
            });
        }
        SessionListReply {
            sessions,
            machines: Some(machines),
            workspaces: Some(workspaces),
            partial: false,
            workspace_filter_applied: None,
        }
    }
}

const SHOWCASE: &[(&str, &str, &str, u64, bool, bool)] = &[
    (
        FIXTURE_SESSION_ID,
        "Review the release checklist",
        "claude-local",
        3,
        false,
        false,
    ),
    (
        SECOND,
        "Rebuild the search index",
        "claude-local",
        18,
        false,
        false,
    ),
    (
        "ses_showcase_tests",
        "Trace the flaky queue test",
        "codex-local",
        60,
        false,
        false,
    ),
    (
        "ses_showcase_history",
        "Restore the session history",
        "antigravity-local",
        120,
        false,
        false,
    ),
    (
        "ses_showcase_layout",
        "Polish the command menu",
        "cursor-local",
        180,
        false,
        false,
    ),
    (
        "ses_showcase_remote",
        "Check the greenhouse sensors",
        "claude-local",
        45,
        true,
        false,
    ),
    (
        "ses_showcase_archive",
        "Migrate the old workspace",
        "claude-local",
        2880,
        false,
        true,
    ),
];

impl super::FixtureSessionSource {
    pub(super) fn prepare_showcase(
        &self,
        clock: std::sync::Arc<dyn agentstudio_link_core::LinkClock>,
    ) -> Result<(), super::SessionSourceError> {
        self.start_daily_turn("release-review")?;
        let second = self.session_named(&SessionRef {
            session_id: SECOND.into(),
            ..fixture_target()
        })?;
        second.enable_daily_driving();
        second.start_daily_turn("index-build")?;
        for &(id, title, _, _, _, _) in SHOWCASE.iter().skip(2) {
            self.register_child(id, clock.clone(), Some(title))?;
        }
        Ok(())
    }
}
