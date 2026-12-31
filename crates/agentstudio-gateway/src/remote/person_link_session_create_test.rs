use super::*;
use crate::session::session_workspace_ext::SessionWorkspaceExtSource;
use agentstudio_gateway_contract::{
    session_commands_ext_wire::{
        SessionAgentProgram, SessionCreateAccess, SessionCreateArguments,
        SessionCreateRefusalReason as Reason, SessionCreateReply as Reply,
    },
    session_contract::EndpointRef,
};
use central_link_protocol::{CentralLinkRpc, session_create_rpc::CreateSessionRpc};
use fleet_rpc::Envelope;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
const MACHINE: &str = "01938a3e-7c2d-7a11-8b22-334455667741";
fn arguments() -> SessionCreateArguments {
    SessionCreateArguments {
        operation_id: "01938a3e-7c2d-7a11-8b22-334455667742".into(),
        target_machine_id: MACHINE.into(),
        endpoint: EndpointRef {
            service_id: MACHINE.into(),
            endpoint_id: "requested".into(),
        },
        workspace_id: None,
        agent_program: SessionAgentProgram::Codex,
        working_directory: "/work".into(),
        access: SessionCreateAccess::WriteRestricted,
        mode: "default".into(),
        model: None,
        effort: None,
        fast: None,
        work_roots: vec![],
        delegate: false,
    }
}
#[cfg(feature = "staged-authority")]
#[tokio::test]
async fn person_link_preserves_the_created_endpoint() {
    check_created_endpoint(false, MACHINE).await;
}
#[cfg(feature = "staged-authority")]
#[tokio::test]
async fn create_session_zero_list_calls_and_immediate_focus() {
    check_created_endpoint(true, MACHINE).await;
}
#[cfg(feature = "staged-authority")]
#[tokio::test]
async fn create_reply_for_another_machine_grants_no_read_address() {
    check_created_endpoint(true, "01938a3e-7c2d-7a11-8b22-334455667749").await;
}
#[cfg(feature = "staged-authority")]
async fn check_created_endpoint(matches_request: bool, reply_machine: &'static str) {
    use crate::remote::central_person_link::{
        LINK_SUBPROTOCOL,
        tests::{AfterReply, FakePersonCentral, bounded},
    };
    use crate::remote::person_link_approvals::tests::person_client;
    use central_link_protocol::{CentralCall, TypedCallResult};
    let central = FakePersonCentral::start(
        Arc::new(move |call| {
            let CentralCall::CreateSession(req) = call else {
                panic!("wrong RPC")
            };
            assert!(!req.body.delegate && req.body.caller_session.is_none());
            assert_eq!(req.body.operation_id, arguments().operation_id);
            let body = serde_json::from_value(serde_json::json!({
                "result": "created",
                "target": {"machineId": reply_machine, "sessionId": "new-session"},
                "centralSessionId": MACHINE,
                "providerEndpoint": {"serviceId": MACHINE, "endpointId": "actual"}
            }))
            .unwrap();
            TypedCallResult::Answered {
                reply: CreateSessionRpc::reply(Envelope {
                    target: req.target.clone(),
                    body,
                }),
            }
        }),
        Some(LINK_SUBPROTOCOL),
        AfterReply::KeepOpen,
    )
    .await;
    let source = LinkWorkspaceExtSource(
        Arc::new(person_client(&central)),
        MACHINE.parse().unwrap(),
        Default::default(),
    );
    let mut args = arguments();
    if matches_request {
        args.endpoint.endpoint_id = "actual".into();
    }
    let result = bounded(
        "create",
        source.create_session(args, CancellationToken::new()),
    )
    .await;
    if reply_machine != MACHINE {
        use crate::remote::link_session_addresses::LinkSessionAddresses;
        assert!(matches!(
            central.calls().as_slice(),
            [CentralCall::CreateSession(_)]
        ));
        assert_eq!(result, Reply::NotKnown);
        assert!(source.2.readable_sessions().is_empty());
        return;
    }
    let Reply::Created {
        provider_endpoint,
        target,
        ..
    } = result
    else {
        panic!("{result:?}")
    };
    assert_eq!(provider_endpoint.endpoint_id, "actual");
    assert_eq!(target.endpoint, provider_endpoint);
    assert_eq!(target.session_id, "new-session");
    assert!(matches!(
        central.calls().as_slice(),
        [CentralCall::CreateSession(_)]
    ));
    if !matches_request {
        assert!(source.2.machine_and_link_session(&target).is_none());
        return;
    }
    use crate::remote::link_session_source::LinkSessionSource;
    use crate::session::session_source::SessionSource;
    let reader = LinkSessionSource::new(
        Arc::new(|command| {
            assert!(matches!(
                command,
                agentstudio_link_core::GatewayCommand::Switch(_)
            ))
        }),
        futures_util::stream::pending(),
        Arc::new(source.2.clone()),
    );
    assert!(
        reader
            .switch_focus(target.clone(), 1)
            .await
            .unwrap()
            .accepted
    );
    assert_eq!(
        source
            .2
            .machine_and_link_session(&target)
            .unwrap()
            .1
            .history,
        1
    );
    assert_eq!(
        source.2.central_session_id(&target).unwrap().to_string(),
        MACHINE
    );
    assert_eq!(central.calls().len(), 1);
}

#[cfg(feature = "staged-authority")]
#[tokio::test]
async fn create_never_replays_a_lost_reply_on_a_reused_socket() {
    use crate::remote::central_person_link::{
        LINK_SUBPROTOCOL,
        tests::{AfterReply, FakePersonCentral, answers, bounded},
    };
    use crate::remote::person_link_approvals::tests::person_client;
    let central = FakePersonCentral::start(
        answers(0, None),
        Some(LINK_SUBPROTOCOL),
        AfterReply::DropCreateReply,
    )
    .await;
    let source = LinkWorkspaceExtSource(
        Arc::new(person_client(&central)),
        MACHINE.parse().unwrap(),
        Default::default(),
    );
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let before = source.create_session(arguments(), cancelled).await;
    assert_eq!(
        before,
        Reply::Refused {
            reason: Reason::CapabilityUnavailable,
            detail: "Person-Link is unavailable before sending createSession".into()
        }
    );
    assert!(central.calls().is_empty());
    bounded("prime socket", source.0.list_person_sessions(None))
        .await
        .unwrap();
    let lost = bounded(
        "create",
        source.create_session(arguments(), CancellationToken::new()),
    )
    .await;
    assert_eq!(lost, Reply::NotKnown);
    assert!(matches!(
        central.calls().as_slice(),
        [
            central_link_protocol::CentralCall::ListPersonSessions(_),
            central_link_protocol::CentralCall::CreateSession(_)
        ]
    ));
    assert_eq!(central.upgrades().len(), 1);
}
