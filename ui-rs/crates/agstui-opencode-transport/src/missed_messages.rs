//! Live messages a fresh cut took in while the store kept its own rows.
//!
//! Saved items that arrive during a fresh cut join the new window when it publishes. The
//! store learns of them from the page it asked for, except when that page is an older one.
use crate::{SwitchboardTransport, opencode_transport::Attachment, transcript_rows::message_row};
use agentstudio_gateway_contract::session_read_wire::DecimalPosition;
use serde_json::Value;
use std::collections::HashMap;

/// The rows the window showed before a fresh cut replaced it.
pub(crate) enum ShownMessages {
    /// The rows down to the live tail.
    ToTail {
        newest: Option<DecimalPosition>,
        rows: HashMap<String, Value>,
    },
    /// The window stopped short of the tail, so the store expects no newer rows.
    ShortOfTail,
}

impl Attachment {
    pub(crate) fn shown_messages(&self) -> ShownMessages {
        if self.projection.newer_trimmed() {
            return ShownMessages::ShortOfTail;
        }
        let messages = self.projection.messages();
        ShownMessages::ToTail {
            newest: messages.last().map(|message| message.position),
            rows: messages
                .iter()
                .filter_map(|message| {
                    let row = message_row(message, self.opened_at_ms)?;
                    Some((message.stable_id.clone(), row))
                })
                .collect(),
        }
    }
}

impl SwitchboardTransport {
    /// Emits each message the fresh cut added after the ones shown, or changed among them.
    pub(crate) fn emit_missed_messages(&self, attachment: &mut Attachment, shown: &ShownMessages) {
        let ShownMessages::ToTail { newest, rows } = shown else {
            return;
        };
        let session = &attachment.target.session_id;
        for message in attachment.projection.messages() {
            let previous = rows.get(&message.stable_id);
            if previous.is_none() && newest.is_some_and(|newest| message.position <= newest) {
                continue;
            }
            let streaming = attachment.started_live_messages.remove(&message.stable_id);
            let opened_at_ms = attachment.opened_at_ms;
            self.emit_message_change(session, message, previous, streaming, opened_at_ms);
        }
    }
}
