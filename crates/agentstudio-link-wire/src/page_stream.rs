//! The checked ending of a page stream: a page counts only after its ending
//! frame followed by a clean finish with nothing after it
//! (`m3-part-2-the-link.html#limits`, V8 "trailing bytes after the ending").
//! Nothing of a stream that fails this check is ever handed on.

use crate::codec::{FramingError, LinkFrameDecoder};
use crate::endings::PageEnd;
use crate::messages::{LinkMessage, RouterFrame};

/// A page stream's frames that passed every check, ready to hand on whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckedPage {
    pub items: Vec<RouterFrame>,
    pub end: PageEnd,
}

/// Reads one page stream's bytes as they arrive and checks its ending.
#[derive(Debug, Default)]
pub struct PageStreamReader {
    decoder: LinkFrameDecoder,
    items: Vec<RouterFrame>,
    end: Option<PageEnd>,
    item_bytes: usize,
}

impl PageStreamReader {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds stream bytes. Any byte after the ending frame fails the page.
    pub fn on_bytes(&mut self, input: &[u8]) -> Result<(), FramingError> {
        if input.is_empty() {
            return Ok(());
        }
        if self.end.is_some() {
            return Err(FramingError::TrailingBytesAfterEnding);
        }
        for frame in self.decoder.feed(input)? {
            if self.end.is_some() {
                return Err(FramingError::TrailingBytesAfterEnding);
            }
            match frame.message {
                LinkMessage::PageItem(item) => {
                    self.item_bytes += item.len();
                    self.items.push(item);
                }
                LinkMessage::PageEnd(end) => self.end = Some(end),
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

    /// The stream finished cleanly: the page is checked only with its ending
    /// and nothing partial.
    pub fn on_fin(self) -> Result<CheckedPage, FramingError> {
        self.decoder.finish()?;
        match self.end {
            Some(end) => Ok(CheckedPage {
                items: self.items,
                end,
            }),
            None => Err(FramingError::MissingEnding),
        }
    }

    /// The stream was reset or abandoned instead of finishing cleanly.
    pub fn on_reset(self) -> FramingError {
        if self.end.is_some() {
            FramingError::MissingFin
        } else {
            FramingError::MissingEnding
        }
    }

    /// Link memory this reader holds: the frame in progress plus items held
    /// until the page is whole.
    pub fn tracked_bytes(&self) -> usize {
        self.decoder.tracked_bytes() + self.item_bytes
    }
}

#[cfg(test)]
#[path = "page_stream_test.rs"]
mod page_stream_test;
