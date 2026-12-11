//! Where a staged prompt's body is cut into pieces (R50, D18). The Router
//! takes each piece as text at its exact byte offset, at most 16 KiB
//! (`session_command_stage_append`), so a text body is cut only on its
//! character boundaries: every piece is whole text, and no character is
//! split across two appends. A body with no boundaries to keep is cut every
//! 16 KiB.

use agentstudio_link_wire::wire_limits::STAGE_PIECE_MAX_BYTES;

/// How one staged body is cut: the byte offset each piece ends at, every
/// piece present and at most `STAGE_PIECE_MAX_BYTES`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StagePiecePlan {
    /// Cut every `STAGE_PIECE_MAX_BYTES`; the last piece takes the rest.
    Fixed { body_bytes: usize },
    /// Cut at these ends, ascending; the last is the body's length.
    Cuts { piece_ends: Vec<usize> },
}

impl StagePiecePlan {
    /// Pieces of a text body, each ending on a character boundary and as
    /// long as the piece size allows.
    pub fn for_text(text: &str) -> Self {
        let mut piece_ends = Vec::new();
        let mut start = 0;
        while start < text.len() {
            let mut end = (start + STAGE_PIECE_MAX_BYTES).min(text.len());
            // A character is at most 4 bytes, so a boundary is at most 3
            // bytes back, and a piece is never empty.
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            piece_ends.push(end);
            start = end;
        }
        Self::Cuts { piece_ends }
    }

    /// The whole body's length.
    pub fn body_bytes(&self) -> usize {
        match self {
            Self::Fixed { body_bytes } => *body_bytes,
            Self::Cuts { piece_ends } => piece_ends.last().copied().unwrap_or(0),
        }
    }

    /// The length of the piece starting at `offset`, `None` past the end.
    pub fn piece_at(&self, offset: usize) -> Option<usize> {
        match self {
            Self::Fixed { body_bytes } => {
                (offset < *body_bytes).then(|| (*body_bytes - offset).min(STAGE_PIECE_MAX_BYTES))
            }
            Self::Cuts { piece_ends } => piece_ends
                .iter()
                .find(|end| **end > offset)
                .map(|end| end - offset),
        }
    }

    /// The memory the plan holds beyond its record: its cut list.
    pub fn tracked_bytes(&self) -> usize {
        match self {
            Self::Fixed { .. } => 0,
            Self::Cuts { piece_ends } => piece_ends.len() * std::mem::size_of::<usize>(),
        }
    }
}

#[cfg(test)]
#[path = "stage_piece_plan_test.rs"]
mod stage_piece_plan_test;
