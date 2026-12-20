use crate::{DriveEvent as Event, ValidatedCommandRequest, ValidatedInterruptRequest};
use agentstudio_gateway_contract::{
    local_approval_wire::{
        GatewayApprovalAnswer, GatewayApprovalOption, GatewayFieldAnswer, GatewayFieldValue,
        GatewayOptionEffect, GatewayOptionLifetime, GatewayQuestionAnswer, GatewayQuestionField,
        GatewayWaitingApproval,
    },
    session_command_wire::{
        CommandNotTakenReason, CommandRefusalCause, SessionCommandOutcome as Outcome,
        SessionCommandResult, UnknownCommandCause,
    },
    session_commands_ext_wire::{
        SessionAgentProgram, SessionCapabilities, SessionCreateAccess, SessionCreateArguments,
        SessionCreateRefusalReason, SessionCreateReply,
    },
    session_contract::{EndpointRef, SessionRef},
};
use serde_json::json;

pub fn target() -> SessionRef {
    SessionRef {
        endpoint: EndpointRef {
            service_id: "00000000-0000-7000-8000-000000000001".into(),
            endpoint_id: "codex".into(),
        },
        session_id: "session".into(),
    }
}

pub fn other() -> SessionRef {
    let mut session = target();
    session.endpoint.endpoint_id = "second".into();
    session
}

pub fn prompt(id: &str) -> Event {
    Event::SubmitPrompt {
        target: target(),
        request: ValidatedCommandRequest::parse(
            json!({"requestId":id,"action":{"kind":"startTurn","text":"draft"}})
                .as_object()
                .unwrap()
                .clone(),
        )
        .unwrap(),
        fallback_composer_text: Some("draft".into()),
    }
}

pub fn interrupt(session: SessionRef, id: &str, turn: &str) -> Event {
    Event::RequestInterrupt {
        target: session,
        request: ValidatedInterruptRequest::parse(
            json!({"requestId":id,"action":{"kind":"interruptTurn","targetTurnId":turn}})
                .as_object()
                .unwrap()
                .clone(),
        )
        .unwrap(),
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum ReplyRule {
    Terminal,
    Wait,
    Poll,
}

pub fn status_refusal() -> Outcome {
    Outcome::NotTaken {
        reason: CommandNotTakenReason::NoRoom,
    }
}

pub fn outcomes() -> [(&'static str, Outcome, ReplyRule); 14] {
    [
        (
            "record",
            Outcome::OnRecord { receipt: u64::MAX },
            ReplyRule::Terminal,
        ),
        ("not admitted", Outcome::NotAdmitted, ReplyRule::Terminal),
        (
            "refused",
            Outcome::Refused {
                reason: CommandRefusalCause::TicketRequired,
            },
            ReplyRule::Terminal,
        ),
        ("cancelled", Outcome::Cancelled, ReplyRule::Terminal),
        ("read", Outcome::Read, ReplyRule::Terminal),
        ("waiting", Outcome::Waiting, ReplyRule::Wait),
        ("in flight", Outcome::InFlight, ReplyRule::Wait),
        ("staging", Outcome::Staging, ReplyRule::Wait),
        ("checking", Outcome::CheckingStatus, ReplyRule::Wait),
        (
            "unknown",
            Outcome::Unknown {
                cause: UnknownCommandCause::LinkDropped,
            },
            ReplyRule::Poll,
        ),
        ("cannot tell", Outcome::CannotTellYet, ReplyRule::Poll),
        ("unreachable", Outcome::Unreachable, ReplyRule::Poll),
        (
            "not taken",
            Outcome::NotTaken {
                reason: CommandNotTakenReason::NoRoom,
            },
            ReplyRule::Terminal,
        ),
        (
            "unknown command",
            Outcome::UnknownCommand,
            ReplyRule::Terminal,
        ),
    ]
}

pub fn result(id: &str, outcome: Outcome) -> SessionCommandResult {
    SessionCommandResult {
        command_id: id.into(),
        outcome,
        returned_text: None,
        router_reply: None,
    }
}

pub fn decision(option_id: u8) -> Event {
    Event::SubmitDecision {
        target: target(),
        request_id: "r".into(),
        operation_id: "op".into(),
        answer: GatewayApprovalAnswer::Approval { option_id },
    }
}

pub fn waiting(id: &str) -> GatewayWaitingApproval {
    GatewayWaitingApproval::ProviderApproval {
        request_id: id.into(),
        title: "Run task".into(),
        description: None,
        subject: None,
        options: (1..=16)
            .map(|id| GatewayApprovalOption {
                id,
                label: format!("Option {id}"),
                effect: GatewayOptionEffect::Allow,
                lasts: GatewayOptionLifetime::ThisRequest,
                allow_always: false,
            })
            .collect(),
    }
}

pub fn create_args() -> SessionCreateArguments {
    SessionCreateArguments {
        operation_id: "new".into(),
        target_machine_id: "machine".into(),
        endpoint: target().endpoint,
        workspace_id: Some("scope".into()),
        agent_program: SessionAgentProgram::Codex,
        working_directory: "project".into(),
        access: SessionCreateAccess::WorkspaceWrite,
        mode: "main".into(),
        model: None,
        effort: None,
        fast: None,
        work_roots: vec![],
        delegate: false,
    }
}

pub fn refusal() -> SessionCreateReply {
    SessionCreateReply::Refused {
        reason: SessionCreateRefusalReason::OperationConflict,
        detail: "different".into(),
    }
}

pub fn capabilities() -> Box<SessionCapabilities> {
    Box::new(SessionCapabilities {
        agent_name: "agent".into(),
        agent_version: "1".into(),
        agent_program: SessionAgentProgram::Codex,
        remote_working_directory: "project".into(),
        create_target: None,
        supports_create: false,
        supports_effort_in_prompt: true,
        supports_skills: true,
        supports_slash_commands: true,
        supports_file_search: false,
        supports_attachments: false,
        supports_structured_staging: false,
        current_model: None,
        current_mode: None,
        models: vec![],
        modes: vec![],
        skills: vec![],
        commands: vec![],
        size_bounds: None,
    })
}

pub fn question(id: &str) -> GatewayWaitingApproval {
    GatewayWaitingApproval::ProviderQuestion {
        request_id: id.into(),
        prompt: "Select a branch".into(),
        fields: vec![GatewayQuestionField::Text {
            field_id: 1,
            label: "Branch".into(),
            description: None,
            required: true,
        }],
    }
}

pub fn question_answer(text: &str) -> GatewayApprovalAnswer {
    GatewayApprovalAnswer::Question {
        answer: GatewayQuestionAnswer::Answered {
            fields: vec![GatewayFieldAnswer {
                field_id: 1,
                value: GatewayFieldValue::Text { value: text.into() },
            }],
        },
    }
}
