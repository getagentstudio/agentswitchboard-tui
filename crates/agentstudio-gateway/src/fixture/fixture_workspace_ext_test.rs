use super::*;
use crate::fixture::read_clock::ManualClock;
use crate::session::session_source::{
    SessionSource, SourcePageOutcome, SourcePageRequest, SourcePageSelector,
};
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
    let ext = FixtureWorkspaceExt::new(source.clone(), ReadClock::Manual(ManualClock::default()))
        .unwrap();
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
        ReadClock::Manual(ManualClock::default()),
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
        let reply = ext
            .capabilities(
                SessionCapabilitiesArguments {
                    target: target.clone(),
                },
                CancellationToken::new(),
            )
            .await;
        let SessionCapabilitiesReply::Ready { capabilities } = reply else {
            panic!("missing fixture catalog")
        };
        let create = capabilities.create_target.unwrap();
        assert_eq!(create.default_access, SessionCreateAccess::WriteRestricted);
        assert_eq!(create.workspace_id, row.workspace_id);
        assert_eq!(capabilities.remote_working_directory, "/workspace/demo");
        assert_eq!(
            capabilities.size_bounds.unwrap().max_attachment_bytes,
            3_000_000
        );
        let files = ext
            .fs_find(
                SessionFsFindArguments {
                    target,
                    query: "src/".into(),
                    limit: 1,
                    entry_type: Some(SessionFsEntryType::File),
                },
                CancellationToken::new(),
            )
            .await;
        assert_eq!(
            files,
            SessionFsFindReply::Ready {
                entries: vec![SessionFsEntry {
                    path: "src/main.rs".into(),
                    entry_type: SessionFsEntryType::File
                }],
                truncated: true
            }
        );
    }
}
