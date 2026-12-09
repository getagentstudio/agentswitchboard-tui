//! The one class table (D14, R13): control and urgent first, then the
//! session on the screen, then everything else.

use crate::wire_messages::StreamKind;

/// The rank an offer is made in. Lower is offered first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OfferClass {
    /// Rank 1: control and urgent commands (hello, switch, endings).
    Control,
    /// Rank 2: the session on the screen (its live text and its page).
    OnScreen,
    /// Rank 3: everything else, taking turns.
    Background,
}

impl OfferClass {
    /// The class of data on a stream of `kind`, for a session that is or is
    /// not the one on the screen.
    pub fn for_stream(kind: StreamKind, session_on_screen: bool) -> Self {
        match kind {
            StreamKind::Control | StreamKind::Command => Self::Control,
            StreamKind::LiveFollow | StreamKind::Page if session_on_screen => Self::OnScreen,
            StreamKind::LiveFollow | StreamKind::Page => Self::Background,
        }
    }

    /// The quiche stream urgency for this class (0 is most urgent). Rank 1 is
    /// urgency 0 (part 2); ranks 2 and 3 are this deliverable's starting
    /// choice and are recorded with every run's settings receipt.
    pub fn quiche_urgency(self) -> u8 {
        match self {
            Self::Control => 0,
            Self::OnScreen => 3,
            Self::Background => 5,
        }
    }
}

#[cfg(test)]
#[path = "stream_classes_test.rs"]
mod stream_classes_test;
