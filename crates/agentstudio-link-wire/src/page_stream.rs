//! The checked ending of a page stream: a page counts only after its ending
//! frame followed by a clean finish with nothing after it
//! (`m3-part-2-the-link.html#limits`, V8 "trailing bytes after the ending"),
//! and a whole ending counts only when every item it declares arrived.
//! Nothing of a stream that fails this check is ever handed on.
//!
//! The reader holds a page within the room set aside for it: the items it
//! has assembled, each with its slot in the item list, plus the frame being
//! read never exceed `PAGE_ROOM_BYTES`, and a frame that would pass it is
//! refused before memory is set aside for it (R14). A frame naming another
//! connection is dropped and counted before it can add to the page (R17).

use crate::read_endings::PageEnd;
use crate::wire_frame_decoder::{FramingError, LinkFrameDecoder, NextFrame};
use crate::wire_limits::PAGE_ROOM_BYTES;
use crate::wire_messages::{ConnectionNumber, LinkMessage, RouterFrame};

/// The room one item takes besides its bytes: its slot in the page's item
/// list, twice over because a growing list holds up to twice its length.
/// An empty item takes room too, so a page cannot grow its list without
/// bound.
pub const PAGE_ITEM_SLOT_BYTES: usize = 2 * std::mem::size_of::<RouterFrame>();

/// A page stream's frames that passed every check, ready to hand on whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckedPage {
    pub items: Vec<RouterFrame>,
    pub end: PageEnd,
}

impl CheckedPage {
    /// The memory the page's items take, and a router call's reply in its
    /// ending: each frame's bytes and its slot, as the reader charged them
    /// against the page's room. Every holder of a checked page (waiting to
    /// be handed on, queued for the screen) counts it this way.
    pub fn storage_bytes(&self) -> usize {
        let reply = match &self.end {
            PageEnd::Answered { reply, .. } => reply.len() + PAGE_ITEM_SLOT_BYTES,
            _ => 0,
        };
        self.items
            .iter()
            .map(|item| item.len() + PAGE_ITEM_SLOT_BYTES)
            .sum::<usize>()
            + reply
    }
}

/// Reads one page stream's bytes as they arrive and checks its ending.
#[derive(Debug)]
pub struct PageStreamReader {
    connection: ConnectionNumber,
    decoder: LinkFrameDecoder,
    items: Vec<RouterFrame>,
    end: Option<PageEnd>,
    /// The page's room its items take: their bytes plus a slot each.
    room_taken: usize,
    stale_frames_dropped: u64,
}

impl PageStreamReader {
    /// A reader for a page stream on `connection`.
    pub fn new(connection: ConnectionNumber) -> Self {
        Self {
            connection,
            decoder: LinkFrameDecoder::new(),
            items: Vec::new(),
            end: None,
            room_taken: 0,
            stale_frames_dropped: 0,
        }
    }

    /// Feeds stream bytes. Any byte after the ending frame fails the page,
    /// and so does a frame that would take the page past its room.
    pub fn on_bytes(&mut self, mut input: &[u8]) -> Result<(), FramingError> {
        if input.is_empty() {
            return Ok(());
        }
        if self.end.is_some() {
            return Err(FramingError::TrailingBytesAfterEnding);
        }
        // The connection a frame names is read before the room it would take
        // is held against the page: a frame of another connection, of any
        // legal size, is dropped and never fails the page.
        while let Some(step) =
            self.decoder
                .next_frame(&mut input, self.room_left(), Some(self.connection))?
        {
            if self.end.is_some() {
                return Err(FramingError::TrailingBytesAfterEnding);
            }
            let NextFrame::Frame(frame) = step else {
                self.stale_frames_dropped += 1;
                continue;
            };
            if frame.connection != self.connection {
                self.stale_frames_dropped += 1;
                continue;
            }
            match frame.message {
                LinkMessage::PageItem(item) => {
                    // The frame fitted the room left; the item it carries
                    // must fit with its slot, or the page fails and nothing
                    // of the item is kept.
                    let taken = item.len() + PAGE_ITEM_SLOT_BYTES;
                    if taken > self.room_left() {
                        return Err(FramingError::OverPageRoom {
                            declared: taken,
                            room: self.room_left(),
                        });
                    }
                    self.room_taken += taken;
                    self.items.push(item);
                }
                LinkMessage::PageEnd(end) => {
                    // A router call's reply rides in its ending and is held
                    // within the same room as the items.
                    if let PageEnd::Answered { reply, .. } = &end {
                        let taken = reply.len() + PAGE_ITEM_SLOT_BYTES;
                        if taken > self.room_left() {
                            return Err(FramingError::OverPageRoom {
                                declared: taken,
                                room: self.room_left(),
                            });
                        }
                        self.room_taken += taken;
                    }
                    self.end = Some(end);
                }
                _ => {
                    return Err(FramingError::UnexpectedMessage(
                        "page stream carries items and one ending",
                    ));
                }
            }
        }
        if self.end.is_some() && self.decoder.has_partial_frame() {
            return Err(FramingError::TrailingBytesAfterEnding);
        }
        Ok(())
    }

    /// The page's room not yet taken by the items it holds and their slots:
    /// what the next frame may set aside while it is read.
    fn room_left(&self) -> usize {
        PAGE_ROOM_BYTES.saturating_sub(self.room_taken)
    }

    /// The stream finished cleanly: the page is checked only with its ending,
    /// nothing partial, and, for a whole page, exactly the items it declares.
    pub fn on_fin(self) -> Result<CheckedPage, FramingError> {
        self.decoder.finish()?;
        let end = self.end.ok_or(FramingError::MissingEnding)?;
        let declared = match &end {
            PageEnd::Whole { item_count, .. } | PageEnd::Answered { item_count, .. } => {
                Some(*item_count)
            }
            _ => None,
        };
        if let Some(item_count) = declared
            && usize::try_from(item_count).ok() != Some(self.items.len())
        {
            return Err(FramingError::ItemCountMismatch {
                declared: item_count,
                received: self.items.len(),
            });
        }
        Ok(CheckedPage {
            items: self.items,
            end,
        })
    }

    /// The stream was reset or abandoned instead of finishing cleanly.
    pub fn on_reset(self) -> FramingError {
        if self.end.is_some() {
            FramingError::MissingFin
        } else {
            FramingError::MissingEnding
        }
    }

    /// True once the page's ending frame has been read.
    pub fn has_ending(&self) -> bool {
        self.end.is_some()
    }

    /// Link memory this reader holds: the frame in progress plus items held
    /// until the page is whole, each with its slot.
    pub fn tracked_bytes(&self) -> usize {
        self.decoder.tracked_bytes() + self.room_taken
    }

    /// Frames naming another connection dropped since the last call.
    pub fn take_stale_frames_dropped(&mut self) -> u64 {
        std::mem::take(&mut self.stale_frames_dropped)
    }
}

#[cfg(test)]
#[path = "page_stream_test.rs"]
mod page_stream_test;

#[cfg(test)]
#[path = "page_stream_campaign_test.rs"]
mod page_stream_campaign_test;
