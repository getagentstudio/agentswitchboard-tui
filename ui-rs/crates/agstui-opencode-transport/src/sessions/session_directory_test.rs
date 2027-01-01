use crate::{SwitchboardTransport, route_backend::Backend};
use agentstudio_gateway_contract::{
    local_approval_wire::{
        ApprovalDecideArguments, ApprovalDecideReply, SessionApprovalsArguments,
        SessionApprovalsReply,
    },
    session_command_wire::{
        SessionBodyRangeArguments, SessionCommandArguments, SessionCommandResult,
        SessionCommandStatusArguments,
    },
    session_commands_ext_wire::{
        SessionCapabilitiesArguments, SessionCreateArguments, SessionCreateReply,
    },
    session_contract::SessionRef,
    session_focus_wire::{SessionFocusArguments, SessionFocusResult},
    session_list_wire::{DirectoryRead, SessionListArguments, SessionListReply},
    session_read_wire::{ReadPageArguments, ReadPageReply, SearchArguments, SearchReply},
};
use agstui_driving_core::{
    BackendError, CapabilitiesResult, DirectoryState, GatewayBackendPort, ObservationStream,
};
use futures_util::future::BoxFuture;
use serde_json::json;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

const HOME_MAC: &str = "m";
const OTHER_MAC: &str = "01a2a0dd-0000-7000-8000-0000000000b2";

struct ScriptedList {
    inner: Backend,
    replies: Mutex<VecDeque<SessionListReply>>,
    modes: Mutex<Vec<Option<DirectoryRead>>>,
}

impl GatewayBackendPort for ScriptedList {
    fn list_sessions(
        &self,
        args: SessionListArguments,
    ) -> BoxFuture<'_, Result<SessionListReply, BackendError>> {
        self.modes.lock().unwrap().push(args.directory_read);
        let reply = self.replies.lock().unwrap().pop_front().unwrap();
        Box::pin(async move { Ok(reply) })
    }
    fn read_page(
        &self,
        a: ReadPageArguments,
    ) -> BoxFuture<'_, Result<ReadPageReply, BackendError>> {
        self.inner.read_page(a)
    }
    fn search(&self, a: SearchArguments) -> BoxFuture<'_, Result<SearchReply, BackendError>> {
        self.inner.search(a)
    }
    fn observe(&self, t: SessionRef) -> BoxFuture<'_, Result<ObservationStream, BackendError>> {
        self.inner.observe(t)
    }
    fn focus_session(
        &self,
        a: SessionFocusArguments,
    ) -> BoxFuture<'_, Result<SessionFocusResult, BackendError>> {
        self.inner.focus_session(a)
    }
    fn submit_command(
        &self,
        a: SessionCommandArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>> {
        self.inner.submit_command(a)
    }
    fn interrupt_command(
        &self,
        a: SessionCommandArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>> {
        self.inner.interrupt_command(a)
    }
    fn command_status(
        &self,
        a: SessionCommandStatusArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>> {
        self.inner.command_status(a)
    }
    fn read_body_range(
        &self,
        a: SessionBodyRangeArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>> {
        self.inner.read_body_range(a)
    }
    fn list_approvals(
        &self,
        a: SessionApprovalsArguments,
    ) -> BoxFuture<'_, Result<SessionApprovalsReply, BackendError>> {
        self.inner.list_approvals(a)
    }
    fn decide_approval(
        &self,
        a: ApprovalDecideArguments,
    ) -> BoxFuture<'_, Result<ApprovalDecideReply, BackendError>> {
        self.inner.decide_approval(a)
    }
    fn create_session(
        &self,
        a: SessionCreateArguments,
    ) -> BoxFuture<'_, Result<SessionCreateReply, BackendError>> {
        self.inner.create_session(a)
    }
    fn session_capabilities(
        &self,
        a: SessionCapabilitiesArguments,
    ) -> BoxFuture<'_, Result<CapabilitiesResult, BackendError>> {
        self.inner.session_capabilities(a)
    }
}

#[tokio::test]
async fn truncated_warm_catchup_publishes_metadata_and_emits_sessions_updated() {
    let endpoint =
        json!({"serviceId":"00000000-0000-0000-0000-000000000001","endpointId":"claude-local"});
    let initial: SessionListReply = serde_json::from_value(json!({
        "partial": false,
        "sessions": [{"machineId": HOME_MAC, "title": "Old", "sessionId": "ses_old", "endpoint": endpoint}],
        "machines": [{"machineId": HOME_MAC, "label": "studio-mac.local", "endpoints": [endpoint], "thisMac": true, "reachable": true}],
        "workspaces": [{"workspaceId": "ws1", "machineId": HOME_MAC, "name": "Alpha"}]
    }))
    .unwrap();
    let truncated: SessionListReply = serde_json::from_value(json!({
        "partial": true,
        "sessions": [
            {"machineId": OTHER_MAC, "title": "Page One", "sessionId": "ses_page1", "endpoint": endpoint},
            {"machineId": HOME_MAC, "title": "Old", "sessionId": "ses_old", "endpoint": endpoint}
        ],
        "machines": [
            {"machineId": HOME_MAC, "label": "studio-mac.local", "endpoints": [endpoint], "thisMac": true, "reachable": true},
            {"machineId": OTHER_MAC, "label": "remote-mac.local", "endpoints": [endpoint], "thisMac": false, "reachable": true}
        ],
        "workspaces": [
            {"workspaceId": "ws1", "machineId": HOME_MAC, "name": "Alpha"},
            {"workspaceId": "ws2", "machineId": HOME_MAC, "name": "Beta"}
        ]
    }))
    .unwrap();
    let finished: SessionListReply = serde_json::from_value(json!({
        "partial": false,
        "sessions": truncated.sessions,
        "machines": truncated.machines,
        "workspaces": truncated.workspaces
    }))
    .unwrap();
    let backend = Arc::new(ScriptedList {
        inner: Backend::default(),
        replies: Mutex::new(VecDeque::from([initial, truncated, finished])),
        modes: Mutex::new(Vec::new()),
    });
    let transport = SwitchboardTransport::new(
        backend.clone(),
        Arc::new(agentstudio_test_support::ManualLinkClock::new()),
        Arc::new(|| "id-1".into()),
        Default::default(),
    )
    .unwrap();

    assert!(transport.refresh_sessions().await);
    assert_eq!(transport.checked_machines_label(None), "studio-mac");
    assert_eq!(transport.workspace_name("ws2"), None);

    let mut events = transport.events.subscribe();
    assert!(!transport.catchup_sessions().await);
    assert_eq!(
        transport.lock().core.directory_state(),
        DirectoryState::Stale { was_complete: true }
    );
    assert_eq!(
        transport.checked_machines_label(None),
        "studio-mac, remote-mac"
    );
    assert_eq!(transport.workspace_name("ws2").as_deref(), Some("Beta"));
    let event_bytes = events
        .try_recv()
        .expect("truncated catch-up must emit switchboard.sessions.updated");
    let event_text = String::from_utf8(event_bytes.to_vec()).unwrap();
    assert!(
        event_text.contains("switchboard.sessions.updated") && event_text.contains("ses_page1"),
        "{event_text}"
    );

    assert!(transport.catchup_sessions().await);
    assert_eq!(
        *backend.modes.lock().unwrap(),
        [
            Some(DirectoryRead::Cached),
            Some(DirectoryRead::Catchup),
            Some(DirectoryRead::Catchup)
        ]
    );
}
