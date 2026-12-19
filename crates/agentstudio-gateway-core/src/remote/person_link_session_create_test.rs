use super::*;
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
#[test]
fn owner_only_create_checks_scope_and_bounds() {
    let valid = request_for(arguments()).unwrap();
    assert!(!valid.delegate && valid.caller_session.is_none());
    for invalid in [
        SessionCreateArguments {
            delegate: true,
            ..arguments()
        },
        SessionCreateArguments {
            mode: "yolo".into(),
            ..arguments()
        },
        SessionCreateArguments {
            working_directory: "/work/../private".into(),
            ..arguments()
        },
        SessionCreateArguments {
            operation_id: "invalid".into(),
            ..arguments()
        },
        SessionCreateArguments {
            work_roots: vec!["/".into(); 65],
            ..arguments()
        },
    ] {
        assert!(request_for(invalid).is_none());
    }
    assert_eq!(
        local_reply(RemoteReply::Refused {
            reason: Refusal::ExecutionFailed {
                message: "remote detail".into()
            }
        }),
        Reply::Refused {
            reason: Reason::ExecutionFailed,
            detail: "remote detail".into()
        }
    );
}
