use agentstudio_gateway_contract::session_command_wire::SessionCommandOutcome as Outcome;
use agstui_driving_core::{CommandLifecycle as Life, TrackedCommand};
pub(crate) fn pollable(lifecycle: &Life) -> bool {
    matches!(
        lifecycle,
        Life::UncertainTransport { .. }
            | Life::Wire(
                Outcome::UnknownCommand
                    | Outcome::Unknown { .. }
                    | Outcome::CannotTellYet
                    | Outcome::Unreachable
            )
    )
}

pub(crate) fn pending(life: &Life) -> bool {
    pollable(life)
        || matches!(
            life,
            Life::Submitting
                | Life::Wire(
                    Outcome::Waiting
                        | Outcome::InFlight
                        | Outcome::Staging
                        | Outcome::CheckingStatus
                )
        )
}

pub(crate) fn stop_failed(command: &TrackedCommand) -> bool {
    match &command.lifecycle {
        Life::Wire(Outcome::OnRecord { .. }) => {
            command.router_reply.as_ref().is_some_and(|reply| {
                !matches!(
                    reply.pointer("/ending/kind").and_then(|v| v.as_str()),
                    Some("stopRequested" | "received")
                )
            })
        }
        life => pollable(life) || !pending(life),
    }
}

pub(crate) fn stop_reason(command: &TrackedCommand) -> &'static str {
    if pollable(&command.lifecycle) {
        "Not sent: the stop was not confirmed. Press Enter again."
    } else {
        "Not sent: the stop failed. Press Enter again."
    }
}
