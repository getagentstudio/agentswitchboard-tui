use super::*;
use crate::clock_tracker::TrackedClock;
use crate::session::session_source::{
    SessionSource, SourcePageOutcome, SourcePageRequest, SourcePageSelector,
};
use agentstudio_gateway_contract::session_commands_ext_wire::SessionCreateAccess;
use agentstudio_gateway_contract::session_contract::InspectArguments;

fn create_args() -> SessionCreateArguments {
    SessionCreateArguments {
        operation_id: "01938a3e-7c2d-7a11-8b22-334455667742".into(),
        target_machine_id: MACHINE.into(),
        workspace_id: Some(WORKSPACE.into()),
        endpoint: fixture_target().endpoint,
        agent_program: SessionAgentProgram::Claude,
        access: SessionCreateAccess::WriteRestricted,
        mode: "code".into(),
        working_directory: ROOT.into(),
        work_roots: vec![],
        delegate: false,
        model: None,
        effort: None,
        fast: None,
    }
}

#[tokio::test]
async fn replay_returns_the_same_empty_child_and_conflict_creates_nothing() {
    let source = Arc::new(FixtureSessionSource::default());
    let ext = FixtureWorkspaceExt::new(source.clone(), Arc::new(TrackedClock::default())).unwrap();
    let mut args = create_args();
    let create = |args| ext.create_session(args, CancellationToken::new());
    let first = create(args.clone()).await;
    assert_eq!(create(args.clone()).await, first);
    args.mode = "plan".into();
    assert!(matches!(
        create(args.clone()).await,
        SessionCreateReply::Refused {
            reason: SessionCreateRefusalReason::OperationConflict,
            ..
        }
    ));
    let SessionCreateReply::Created { target, .. } = first else {
        panic!("a new session")
    };
    let inspected = source
        .inspect(InspectArguments {
            target: target.clone(),
        })
        .await
        .unwrap();
    assert_eq!(inspected.target, target);
    let page = source
        .read_page(
            SourcePageRequest {
                target: target.clone(),
                selector: SourcePageSelector::Newest,
                item_limit: 32,
                max_bytes: 4096,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(matches!(page, SourcePageOutcome::Page(ref page) if page.items.is_empty()));
    let list = ext.list_sessions(None);
    assert_eq!(list.sessions.len(), 3);
    assert_eq!(list.sessions[2].session_id, target.session_id);
    args.operation_id = "01938a3e-7c2d-7a11-8b22-334455667743".into();
    assert!(
        matches!(create(args).await, SessionCreateReply::Created { target: next, .. } if next != target)
    );
}

#[tokio::test]
async fn picker_sessions_have_distinct_create_targets_and_file_search_is_bounded() {
    let ext = FixtureWorkspaceExt::new(
        Arc::new(FixtureSessionSource::default()),
        Arc::new(TrackedClock::default()),
    )
    .unwrap();
    let list = ext.list_sessions(None);
    assert_eq!(list.sessions.len(), 2);
    assert_ne!(list.sessions[0].workspace_id, list.sessions[1].workspace_id);
    for row in list.sessions {
        let target = SessionRef {
            session_id: row.session_id,
            ..fixture_target()
        };
        let capabilities = ext.catalog(&target).unwrap();
        assert_eq!(
            capabilities.working_directory.as_deref(),
            Some("/workspace/demo")
        );
        assert_eq!(capabilities.current.effort.as_deref(), Some("default"));
        assert!(!capabilities.models.is_empty());
        for model in &capabilities.models {
            assert_eq!(
                model.efforts,
                ["default", "low", "medium", "high", "xhigh", "max"]
            );
        }
        assert_eq!(capabilities.attachments.max_bytes, 10 * 1024 * 1024);
        assert!(
            !capabilities
                .attachments
                .media_types
                .iter()
                .any(|m| m == "application/pdf")
        );
        let options = ext
            .answer_client(ClientTool::SessionStartOptions {
                workspace_id: row.workspace_id.unwrap(),
                endpoint: target.endpoint.clone(),
            })
            .unwrap();
        assert_eq!(
            options["agents"][0]["endpoint"],
            serde_json::json!(target.endpoint)
        );
        assert_eq!(options["folders"][0], ROOT);
        let files = ext
            .answer_client(ClientTool::SessionFilesFind {
                target,
                query: "src/".into(),
                kind: client::FileFilter::File,
                limit: 1,
            })
            .unwrap();
        assert_eq!(
            files,
            serde_json::json!({"entries":[{"path":"src/main.rs","kind":"file"}],"truncated":true})
        );
    }
}

#[test]
fn auto_is_a_valid_change_even_when_the_catalog_only_names_explicit_modes() {
    let ext = FixtureWorkspaceExt::new(
        Arc::new(FixtureSessionSource::default()),
        Arc::new(TrackedClock::default()),
    )
    .unwrap();
    let reply = ext
        .answer_client(ClientTool::SessionSettingsChange {
            target: fixture_target(),
            model: None,
            effort: None,
            mode: Some("auto".into()),
        })
        .unwrap();
    assert_eq!(reply["current"]["mode"], "auto");
    assert_eq!(reply["applied"]["mode"], "auto");
}

#[test]
fn file_completion_at_the_root_lists_only_immediate_files_and_folders() {
    let ext = FixtureWorkspaceExt::new(
        Arc::new(FixtureSessionSource::default()),
        Arc::new(TrackedClock::default()),
    )
    .unwrap();
    let find = |kind, query: &str| {
        ext.answer_client(ClientTool::SessionFilesFind {
            target: fixture_target(),
            query: query.into(),
            kind,
            limit: 20,
        })
        .unwrap()
    };
    assert_eq!(
        find(client::FileFilter::Any, "")["entries"],
        serde_json::json!([
           {"path":"src","kind":"directory"},{"path":"docs","kind":"directory"},{"path":"README.md","kind":"file"}
        ])
    );
    assert_eq!(
        find(client::FileFilter::Directory, "src")["entries"],
        serde_json::json!([{"path":"src","kind":"directory"}])
    );
    assert_eq!(
        find(client::FileFilter::Any, "nothing-matches")["entries"],
        serde_json::json!([])
    );
}

#[test]
fn fixture_advertises_codex_disconnection_and_antigravity_pdf() {
    for scenario in [ClientScenario::Codex, ClientScenario::Antigravity] {
        let mut source = FixtureSessionSource::default();
        source.client_scenario = scenario;
        let ext =
            FixtureWorkspaceExt::new(Arc::new(source), Arc::new(TrackedClock::default())).unwrap();
        let caps = ext
            .answer_client(ClientTool::SessionCapabilities {
                target: fixture_target(),
            })
            .unwrap();
        assert_eq!(caps["attachments"]["maxBytes"], 10 * 1024 * 1024);
        if scenario == ClientScenario::Codex {
            assert_eq!(caps["agentProgram"], "codex");
            assert_eq!(caps["state"], "notLoaded");
            for key in ["changeSettings", "attach", "findFiles", "compact", "fork"] {
                assert_eq!(caps["can"][key]["no"], "routerNotConnected");
            }
        } else {
            assert_eq!(caps["agentProgram"], "antigravity");
            assert!(
                caps["attachments"]["mediaTypes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|m| m == "application/pdf")
            );
        }
    }
}

#[tokio::test]
async fn listed_codex_without_a_log_refuses_reads_search_and_commands() {
    use crate::session::session_source::DrivingCall;
    let source = Arc::new(
        FixtureSessionSource::from_recorded_turns_json(
            r#"{"clientScenario":"codexNoLog","turns":[]}"#,
            Arc::new(TrackedClock::default()),
        )
        .unwrap(),
    );
    let ext = FixtureWorkspaceExt::new(source.clone(), Arc::new(TrackedClock::default())).unwrap();
    let target = source.listed_target();
    let listing = ext.list_sessions(None);
    assert_eq!(target.endpoint.endpoint_id, "codex-local");
    assert_eq!(
        listing.sessions[0].endpoint.as_ref(),
        Some(&target.endpoint)
    );
    assert!(listing.machines.unwrap()[0].reachable);
    for tool in [
        ClientTool::SessionCapabilities {
            target: target.clone(),
        },
        ClientTool::SessionFilesFind {
            target: target.clone(),
            query: "src".into(),
            kind: client::FileFilter::Any,
            limit: 10,
        },
    ] {
        assert_eq!(
            ext.answer_client(tool).unwrap(),
            serde_json::json!({"kind":"refused"})
        );
    }
    assert!(
        source
            .read_page(
                SourcePageRequest {
                    target: target.clone(),
                    selector: SourcePageSelector::Newest,
                    item_limit: 20,
                    max_bytes: 65536
                },
                CancellationToken::new()
            )
            .await
            .is_err()
    );
    let request=serde_json::from_value(serde_json::json!({"requestId":"01938a3e-7c2d-7a11-8b22-334455667742","action":{"kind":"compactSession"}})).unwrap();
    assert!(matches!(
        source.drive(DrivingCall::Submit { target, request }).await,
        Err(SessionSourceError::Denied)
    ));
}

#[tokio::test]
async fn showcase_directory_and_local_activity_come_from_the_script() {
    use agentstudio_gateway_contract::session_activity::Activity;
    let clock = Arc::new(TrackedClock::default());
    let source = Arc::new(
        FixtureSessionSource::from_recorded_turns_json(
            r#"{"clientScenario":"gate0Showcase","turns":[]}"#,
            clock.clone(),
        )
        .unwrap(),
    );
    let workspace = FixtureWorkspaceExt::new(source.clone(), clock).unwrap();
    let list = workspace.list_sessions(None);
    let machines = list.machines.unwrap();
    assert_eq!(machines.len(), 2);
    assert!(machines[0].this_mac && !machines[1].this_mac);
    assert_eq!(machines[0].endpoints.len(), 4);
    assert_eq!(machines[1].endpoints.len(), 1);
    assert_eq!(list.sessions.len(), 7);
    assert!(
        list.sessions
            .iter()
            .any(|s| s.session_state.as_deref() == Some("ended"))
    );
    let first = source
        .local_activity(fixture_target(), CancellationToken::new())
        .await;
    assert!(
        matches!(
            first,
            Activity::Running {
                waiting: Some(1..),
                ..
            }
        ),
        "{first:?}"
    );
    let second = source
        .local_activity(
            SessionRef {
                session_id: SECOND.into(),
                ..fixture_target()
            },
            CancellationToken::new(),
        )
        .await;
    assert!(
        matches!(
            second,
            Activity::Running {
                waiting: Some(0),
                ..
            }
        ),
        "{second:?}"
    );
}

#[test]
fn temporary_children_are_hidden_and_keep_is_final() {
    let source = Arc::new(FixtureSessionSource::default());
    let ext = FixtureWorkspaceExt::new(source.clone(), Arc::new(TrackedClock::default())).unwrap();
    let count = || ext.list_sessions(None).sessions.len();
    let before = count();
    for keep in [false, true] {
        let request_id = if keep { "keep" } else { "discard" }.to_string();
        let reply = ext
            .answer_client(ClientTool::SessionSideFork {
                target: fixture_target(),
                request_id: request_id.clone(),
            })
            .unwrap();
        let target: SessionRef = serde_json::from_value(reply["child"].clone()).unwrap();
        let lease_id = reply["leaseId"].as_str().unwrap().to_owned();
        let dispose = |lease_id: String| {
            ext.answer_client(ClientTool::SessionSideDispose {
                target: target.clone(),
                request_id: request_id.clone(),
                lease_id,
            })
            .unwrap()
        };
        assert_eq!(count(), before);
        assert_eq!(dispose("wrong".into())["kind"], "refused");
        assert!(source.session_named(&target).is_ok());
        if keep {
            let saved = ext
                .answer_client(ClientTool::SessionSideKeep {
                    target: target.clone(),
                    request_id: request_id.clone(),
                    lease_id: lease_id.clone(),
                })
                .unwrap();
            assert_eq!(saved["kept"]["session"], reply["child"]);
            assert_eq!(dispose(lease_id)["kind"], "refused");
            assert!(source.session_named(&target).is_ok());
            assert_eq!(count(), before + 1);
        } else {
            assert_eq!(dispose(lease_id.clone())["disposed"], true);
            assert_eq!(dispose(lease_id)["disposed"], true);
            assert!(source.session_named(&target).is_err());
            assert_eq!(count(), before);
        }
    }
}

#[test]
fn inline_questions_poll_cancel_and_never_add_a_session() {
    use agentstudio_gateway_contract::session_commands_ext_wire::side_question::SideQuestionReply;
    let ext = FixtureWorkspaceExt::new(Arc::default(), Arc::new(TrackedClock::default())).unwrap();
    let before = ext.list_sessions(None);
    let call = |tool| {
        let value = ext.answer_client(tool).unwrap();
        serde_json::from_value::<SideQuestionReply>(value.clone()).unwrap();
        value
    };
    for question in [
        "notOfferedByAgent",
        "chatNotLoaded",
        "busy",
        "timedOut",
        "endedUnknown",
        "providerFailed",
        "answer",
        "cancel",
    ] {
        let request_id = question.to_string();
        let reply = call(ClientTool::SessionSideQuestion {
            target: fixture_target(),
            request_id: request_id.clone(),
            question: question.into(),
        });
        let status = || {
            call(ClientTool::SessionSideQuestionStatus {
                target: fixture_target(),
                request_id: request_id.clone(),
            })
        };
        match question {
            "answer" => {
                assert_eq!(reply["outcome"], "running");
                assert_eq!(status()["outcome"], "answered");
            }
            "cancel" => {
                let cancelled = call(ClientTool::SessionSideQuestionCancel {
                    target: fixture_target(),
                    request_id: request_id.clone(),
                });
                assert_eq!(cancelled["reason"], "cancelled");
                assert_eq!(status(), cancelled);
            }
            _ => {
                assert_eq!(reply["reason"], question);
                assert_eq!(status(), reply);
            }
        }
    }
    assert_eq!(ext.list_sessions(None), before);
}

#[test]
fn fixture_account_recovery_reuses_the_pending_id_and_replays_the_receipt() {
    use agentstudio_gateway_contract::session_commands_ext_wire::AccountSwitchTiming;
    let mut source = FixtureSessionSource::default();
    source.client_scenario = ClientScenario::AccountRollback;
    let ext =
        FixtureWorkspaceExt::new(Arc::new(source), Arc::new(TrackedClock::default())).unwrap();
    let options = || {
        ext.answer_client(ClientTool::SessionAccountOptions {
            target: fixture_target(),
        })
        .unwrap()
    };
    let snapshot = options();
    let pending = &snapshot["switchState"];
    assert_eq!(pending["kind"], "rollbackPending");
    let retry = |request_id: &str| {
        ext.answer_client(ClientTool::SessionAccountSwitch {
            target: fixture_target(),
            request_id: request_id.to_owned(),
            target_profile_id: Some("restore".into()),
            timing: AccountSwitchTiming::AtTurnEnd,
        })
        .unwrap()
    };
    assert_eq!(
        retry("01938a3e-7c2d-7a11-8b22-334455667711")["code"],
        "rollbackPending"
    );
    assert_eq!(&options()["switchState"], pending);
    let id = pending["requestId"].as_str().unwrap();
    let answer = retry(id);
    assert_eq!(answer["kind"], "rolledBack");
    assert_eq!(retry(id), answer);
    assert_eq!(options()["switchState"]["kind"], "idle");
}
