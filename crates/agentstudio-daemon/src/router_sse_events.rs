//! Reading the Router's `text/event-stream` answer to a follow call: each event
//! is one `data:` payload, a JSON-RPC message, ended by a blank line
//! (`collaboration-mcp` `session_read_tools.rs`, `follow_event`). The decoder
//! holds at most one event's bytes; an event past its bound is refused rather
//! than grown (R14).

/// Why the event stream cannot be read further.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SseDecodeError {
    #[error("an event of more than {limit} bytes")]
    EventTooLarge { limit: usize },
    #[error("an event that is not UTF-8")]
    NotText,
}

/// Splits an event stream into its events' `data` payloads.
#[derive(Debug)]
pub struct SseEventDecoder {
    pending: Vec<u8>,
    event_limit: usize,
}

impl SseEventDecoder {
    /// A decoder that refuses an event over `event_limit` bytes.
    pub fn new(event_limit: usize) -> Self {
        Self {
            pending: Vec::new(),
            event_limit,
        }
    }

    /// Feeds body bytes and returns every event they complete, in order.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<Vec<String>, SseDecodeError> {
        self.pending.extend_from_slice(bytes);
        let mut events = Vec::new();
        while let Some((end, separator)) = event_end(&self.pending) {
            let raw: Vec<u8> = self.pending.drain(..end + separator).take(end).collect();
            if raw.len() > self.event_limit {
                return Err(SseDecodeError::EventTooLarge {
                    limit: self.event_limit,
                });
            }
            let text = String::from_utf8(raw).map_err(|_| SseDecodeError::NotText)?;
            if let Some(data) = event_data(&text) {
                events.push(data);
            }
        }
        if self.pending.len() > self.event_limit {
            return Err(SseDecodeError::EventTooLarge {
                limit: self.event_limit,
            });
        }
        Ok(events)
    }

    /// Bytes held for an event not yet complete.
    pub fn held_bytes(&self) -> usize {
        self.pending.len()
    }
}

/// Where the first complete event ends, and how long its blank-line separator is.
fn event_end(bytes: &[u8]) -> Option<(usize, usize)> {
    let lf = bytes
        .windows(2)
        .position(|pair| pair == b"\n\n")
        .map(|at| (at, 2));
    let crlf = bytes
        .windows(4)
        .position(|quad| quad == b"\r\n\r\n")
        .map(|at| (at, 4));
    match (lf, crlf) {
        (Some(lf), Some(crlf)) => Some(if lf.0 <= crlf.0 { lf } else { crlf }),
        (one, other) => one.or(other),
    }
}

/// The event's `data` lines joined by newlines, or `None` for an event with no
/// data (a comment or keep-alive).
fn event_data(event: &str) -> Option<String> {
    let lines: Vec<&str> = event
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .filter_map(|line| {
            line.strip_prefix("data:")
                .map(|data| data.strip_prefix(' ').unwrap_or(data))
        })
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

#[cfg(test)]
#[path = "router_sse_events_test.rs"]
mod tests;
