//! A saved pending call can outlive its turn. Keep the saved state intact for late results.
use crate::{ProjectedMessage, SessionProjection};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ToolActivity {
    #[default]
    Idle,
    Running(String),
    Unknown,
}

impl ToolActivity {
    pub fn observed(projection: &SessionProjection) -> Self {
        if projection.observation_lost()
            || projection.turn_unresolved()
            || projection.needs_fresh_cut()
        {
            Self::Unknown
        } else {
            projection
                .running_turn_id()
                .map_or(Self::Idle, |id| Self::Running(id.into()))
        }
    }

    pub fn inactive_label(&self, message: &ProjectedMessage) -> Option<&'static str> {
        match self {
            Self::Running(id) if message.turn_id.as_ref() == Some(id) => None,
            Self::Unknown => Some("Status unknown"),
            Self::Idle | Self::Running(_) => Some("Stopped"),
        }
    }
}
