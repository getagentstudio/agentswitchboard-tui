//! Live messages a fresh cut took in while the store kept its own rows.
//!
//! Saved items that arrive during a fresh cut join the new window when it publishes. The
//! store learns of them from the page it asked for, except when that page is an older one.
use crate::{SwitchboardTransport, attached_session::Attachment};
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

impl ShownMessages {
    pub(crate) fn of(attachment: &Attachment) -> Self {
        if attachment.projection.newer_trimmed() {
            return ShownMessages::ShortOfTail;
        }
        let messages = attachment.projection.messages();
        ShownMessages::ToTail {
            newest: messages.last().map(|message| message.position),
            rows: messages
                .iter()
                .filter_map(|message| {
                    let row = attachment
                        .labels
                        .message_row(message, attachment.opened_at_ms)?;
                    Some((message.stable_id.clone(), row))
                })
                .collect(),
        }
    }

    pub(crate) fn continues(
        &self,
        old: &agstui_projection::SessionProjection,
        new: &agstui_projection::SessionProjection,
    ) -> bool {
        use agentstudio_gateway_contract::session_read_wire::SessionPosition as Position;
        let same = match (old.as_of(), new.as_of()) {
            (
                Some(Position::SavedHistory { history_id: a, .. }),
                Some(Position::SavedHistory { history_id: b, .. }),
            ) => a == b,
            (
                Some(Position::InMemoryRun {
                    router_run_id: a, ..
                }),
                Some(Position::InMemoryRun {
                    router_run_id: b, ..
                }),
            ) => a == b,
            _ => false,
        };
        if !same {
            return false;
        }
        match self {
            Self::ShortOfTail => false,
            Self::ToTail { newest: None, .. } => {
                matches!(new.older(), agstui_projection::OlderEdge::Exhausted)
            }
            Self::ToTail {
                newest: Some(last), ..
            } => new.messages().iter().any(|row| row.position == *last),
        }
    }
    /// Emits each message the fresh cut added after the ones shown, or changed among them.
    pub(crate) fn emit_missed(
        &self,
        transport: &SwitchboardTransport,
        attachment: &mut Attachment,
    ) {
        let ShownMessages::ToTail { newest, rows } = self else {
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
            transport.emit_message_change(
                session,
                &attachment.labels,
                message,
                previous,
                streaming,
                opened_at_ms,
            );
        }
    }
}
