//! A pending call follows one observed turn. Losing the stream does not reopen older calls.
use crate::{ProjectedMessage, SessionProjection};
use agentstudio_gateway_contract::session_read_wire::DecimalPosition;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ToolActivity {
    #[default]
    AwaitingBaseline,
    Idle,
    Running {
        id: String,
        after: Option<DecimalPosition>,
    },
    Lost {
        id: String,
        after: Option<DecimalPosition>,
    },
}
impl ToolActivity {
    pub fn observed(&self, projection: &SessionProjection, lost: bool) -> Self {
        if lost
            || projection.observation_lost()
            || projection.turn_unresolved()
            || projection.needs_fresh_cut()
        {
            return match self {
                Self::Running { id, after } => Self::Lost {
                    id: id.clone(),
                    after: *after,
                },
                Self::Lost { id, .. } if id.is_empty() => {
                    Self::AwaitingBaseline.observed(projection, true)
                }
                Self::AwaitingBaseline => Self::Lost {
                    id: projection
                        .messages()
                        .iter()
                        .rev()
                        .find_map(|m| m.turn_id.clone())
                        .unwrap_or_default(),
                    after: None,
                },
                prior => prior.clone(),
            };
        }
        let Some(turn) = projection.running_turn_id() else {
            return Self::Idle;
        };
        let after = match self {
            Self::Running { id, after } | Self::Lost { id, after } if id == turn => *after,
            _ => {
                let rows = projection.messages();
                // An opening snapshot can already contain the start of this turn.
                rows.iter()
                    .take_while(|m| m.turn_id.as_deref() != Some(turn))
                    .last()
                    .map(|m| m.position)
            }
        };
        Self::Running {
            id: turn.to_owned(),
            after,
        }
    }
    pub fn inactive_label(&self, message: &ProjectedMessage) -> Option<&'static str> {
        self.label_at(message.turn_id.as_deref(), message.position)
    }
    pub fn label_at(&self, turn: Option<&str>, position: DecimalPosition) -> Option<&'static str> {
        match self {
            Self::AwaitingBaseline => None,
            Self::Idle => Some("Stopped"),
            Self::Running { id, after } | Self::Lost { id, after } => {
                if turn.is_none() && matches!(self, Self::Running { .. }) {
                    return None;
                }
                let belongs = turn.map_or_else(
                    || after.is_none_or(|old| position > old),
                    |reported| reported == id,
                );
                if !belongs {
                    Some("Stopped")
                } else if matches!(self, Self::Lost { .. }) {
                    Some("Status unknown")
                } else {
                    None
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "tool_activity_test.rs"]
mod tests;
