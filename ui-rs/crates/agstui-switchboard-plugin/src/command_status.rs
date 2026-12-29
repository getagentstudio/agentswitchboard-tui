use super::{ActiveSession, CommandRefusalCause, Life, Outcome, TrackedCommand};
pub(super) fn label(lifecycle: &Life, compact: bool) -> &'static str {
    let (full, short) = match lifecycle {
        Life::Submitting => ("Sending…", "Sending"),
        Life::UncertainTransport { .. } => ("Connection uncertain", "Uncertain"),
        Life::Wire(outcome) => match outcome {
            Outcome::Waiting => ("Queued", "Queued"),
            Outcome::InFlight => ("Running", "Running"),
            Outcome::Staging => ("Preparing…", "Prep"),
            Outcome::CheckingStatus => ("Checking status…", "Checking"),
            Outcome::Unknown { .. } => ("Status unknown", "Unknown"),
            Outcome::CannotTellYet => ("Not known yet", "Not known yet"),
            Outcome::Unreachable => ("Offline", "Offline"),
            Outcome::UnknownCommand => (
                "Not known yet: look at the chat before you send it again",
                "Not known yet",
            ),
            Outcome::NotTaken { .. } => ("Not sent", "Not sent"),
            Outcome::OnRecord { .. } => ("Ready", "Ready"),
            Outcome::NotAdmitted => ("Session not admitted", "Not admitted"),
            Outcome::Refused { reason } => (
                match reason {
                    CommandRefusalCause::NotAdmitted => "Refused: session not admitted",
                    CommandRefusalCause::BadRequest => "Refused: invalid request",
                    CommandRefusalCause::TicketRequired => "Refused: ticket required",
                    CommandRefusalCause::NoRoom => "Refused: queue full",
                    CommandRefusalCause::IdentityNotCurrent => {
                        "Refused: identity no longer current"
                    }
                },
                "Refused",
            ),
            Outcome::Cancelled => ("Cancelled", "Cancelled"),
            Outcome::Read => ("Read", "Read"),
        },
    };
    if compact { short } else { full }
}

pub(super) fn pollable(lifecycle: &Life) -> bool {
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

pub(super) fn pending(life: &Life) -> bool {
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

pub(super) fn command_label(
    command: &TrackedCommand,
    active: &ActiveSession,
    compact: bool,
) -> String {
    if matches!(command.lifecycle, Life::Wire(Outcome::OnRecord { .. })) {
        if active.running_turn_id.is_some() {
            return "Running".into();
        }
        // The receipt survives the turn. Only the live list still knows what waits.
        if active.has_waiting_prompts()
            && command
                .router_reply
                .as_ref()
                .and_then(|reply| reply.pointer("/ending/kind")?.as_str())
                == Some("queued")
        {
            return "Queued".into();
        }
    }
    label(&command.lifecycle, compact).into()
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

use super::{COMMANDS, Controls, Host, SwitchboardPluginState};
impl SwitchboardPluginState {
    pub fn reconnect_available(&self, session: &str) -> bool {
        self.snapshot().active.is_some_and(|active| {
            active.target.session_id == session
                && Controls::read(&active, self).enabled(super::RECONNECT)
        })
    }
}

pub(super) fn update_commands(host: &dyn Host, state: &SwitchboardPluginState) {
    let screen = state.snapshot();
    let controls = screen
        .active
        .as_ref()
        .map(|active| Controls::read(active, state));
    for (name, _) in COMMANDS {
        let enabled = controls.as_ref().is_some_and(|c| c.enabled(name));
        host.set_enabled(name, enabled);
    }
}
