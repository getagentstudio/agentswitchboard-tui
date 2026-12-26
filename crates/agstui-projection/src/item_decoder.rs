//! Decode once at the wire boundary. A future body may still carry a usable message key.
use crate::{
    HistoryScope, MessageIdentity, ProjectedItem, ProjectedPlanEntry, ProjectedToolCall,
    PublishError, SanitizedText, UnsupportedRole,
};
use agentstudio_gateway_contract::{
    observation_records::RawRouterItem, session_read_wire::DecimalPosition,
};
use serde::Deserialize;
use switchboard_session_payloads::{
    AssistantBody, GroupId, Item, ItemBody, ItemId, SessionBody, UsageMetric, UserBody,
};

#[derive(Deserialize)]
struct ItemHead {
    id: ItemId,
    order: DecimalPosition,
    // A future shape's malformed time must not make the whole item unreadable.
    #[serde(rename = "firstSeenAtMs")]
    first_seen_at_ms: Option<serde_json::Value>,
    body: BodyHead,
}
#[derive(Deserialize)]
struct BodyHead {
    kind: String,
    group: Option<GroupHead>,
    body: Option<KindHead>,
}
#[derive(Deserialize)]
struct GroupHead {
    id: GroupId,
    #[serde(rename = "order")]
    _order: DecimalPosition,
}
#[derive(Deserialize)]
struct KindHead {
    kind: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ItemPlace {
    pub order: DecimalPosition,
    pub bytes: usize,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct DecodedItem {
    pub place: ItemPlace,
    pub group: Option<String>,
    pub usage: bool,
    pub first_seen_at_ms: Option<u64>,
    pub item: ProjectedItem,
}

impl DecodedItem {
    pub fn identity(&self, scope: HistoryScope) -> MessageIdentity {
        match &self.group {
            Some(id) => MessageIdentity::AssistantGroup {
                scope,
                group_id: id.clone(),
            },
            None => MessageIdentity::Item {
                scope,
                item_id: self.item.item_id().to_owned(),
            },
        }
    }
    pub fn decode(raw: &RawRouterItem) -> Result<Self, PublishError> {
        let bytes = raw.byte_len();
        if let Ok(Item {
            id,
            order,
            first_seen_at_ms,
            body,
            ..
        }) = serde_json::from_str::<Item>(raw.as_str())
        {
            let place = ItemPlace {
                order: DecimalPosition(order.get()),
                bytes,
            };
            let group = match &body {
                ItemBody::Assistant { group, .. } => Some(group.id.as_str().to_owned()),
                _ => None,
            };
            let item = project_body(id.into(), body, raw.as_str())
                .map_err(|_| PublishError::InvalidPage("unreadable tool input"))?;
            return Ok(Self {
                place,
                group,
                usage: matches!(item, ProjectedItem::Usage { .. }),
                first_seen_at_ms: Some(first_seen_at_ms.get()),
                item,
            });
        }
        let ItemHead {
            id,
            order,
            first_seen_at_ms,
            body,
        } = serde_json::from_str(raw.as_str())
            .map_err(|_| PublishError::InvalidPage("invalid item head"))?;
        if body.kind.is_empty() {
            return Err(PublishError::InvalidPage("missing body kind"));
        }
        let group = if body.kind == "assistant" {
            Some(
                body.group
                    .ok_or(PublishError::InvalidPage("missing assistant group"))?
                    .id
                    .into(),
            )
        } else {
            None
        };
        let subkind = body
            .body
            .as_ref()
            .map_or(body.kind.as_str(), |b| b.kind.as_str());
        Ok(Self {
            place: ItemPlace { order, bytes },
            group,
            usage: body.kind == "session" && subkind == "usage",
            first_seen_at_ms: first_seen_at_ms
                .as_ref()
                .and_then(serde_json::Value::as_u64),
            item: ProjectedItem::Unsupported {
                item_id: id.into(),
                role: UnsupportedRole::Unknown(SanitizedText::sanitize(&body.kind)),
                source_kind: SanitizedText::sanitize(subkind),
                text: None,
            },
        })
    }
}

fn project_body(item_id: String, body: ItemBody, item: &str) -> serde_json::Result<ProjectedItem> {
    Ok(match body {
        ItemBody::User {
            body:
                UserBody::Message {
                    text,
                    sender,
                    display_alias,
                    mut body_ref,
                },
        } => {
            if let Some(reference) = &mut body_ref {
                reference.name = SanitizedText::sanitize(&reference.name).as_str().to_owned();
                reference.media_type = SanitizedText::sanitize(&reference.media_type)
                    .as_str()
                    .to_owned();
            }
            ProjectedItem::UserMessage {
                item_id,
                text: text.into(),
                sender: SanitizedText::sanitize(&sender),
                display_alias: display_alias.as_deref().map(SanitizedText::sanitize),
                body_ref,
            }
        }
        ItemBody::Assistant { body, .. } => match body {
            AssistantBody::Message { text } => ProjectedItem::AssistantMessage {
                item_id,
                text: text.into(),
            },
            AssistantBody::Thinking { text } => ProjectedItem::AssistantThinking {
                item_id,
                text: text.into(),
            },
            AssistantBody::ToolCall { call } => {
                ProjectedItem::ToolCall(Box::new(ProjectedToolCall::project(item_id, *call, item)?))
            }
            AssistantBody::Plan { entries } => ProjectedItem::Plan {
                item_id,
                entries: entries
                    .into_iter()
                    .map(|e| ProjectedPlanEntry {
                        text: SanitizedText::sanitize(&e.text),
                        state: e.state,
                        priority: e.priority,
                    })
                    .collect(),
            },
            AssistantBody::Other { source_kind, text } => {
                unsupported(item_id, UnsupportedRole::Assistant, &source_kind, text)
            }
        },
        ItemBody::Session { body } => match body {
            SessionBody::Notice { text } => ProjectedItem::SessionNotice {
                item_id,
                text: SanitizedText::sanitize(&text),
            },
            SessionBody::SettingChange { text } => ProjectedItem::SettingChange {
                item_id,
                text: SanitizedText::sanitize(&text),
            },
            SessionBody::Usage { mut reading } => {
                if let UsageMetric::Other { source_name } = &mut reading.metric {
                    *source_name = SanitizedText::sanitize(source_name).as_str().to_owned();
                }
                ProjectedItem::Usage { item_id, reading }
            }
            SessionBody::OversizedNotice {
                original_kind,
                full_bytes,
            } => ProjectedItem::OversizedNotice {
                item_id,
                original_kind: SanitizedText::sanitize(&original_kind),
                full_bytes: full_bytes.get(),
            },
            SessionBody::Other { source_kind, text } => {
                unsupported(item_id, UnsupportedRole::Session, &source_kind, text)
            }
        },
    })
}

fn unsupported(
    item_id: String,
    role: UnsupportedRole,
    kind: &str,
    text: Option<String>,
) -> ProjectedItem {
    ProjectedItem::Unsupported {
        item_id,
        role,
        source_kind: SanitizedText::sanitize(kind),
        text: text.as_deref().map(SanitizedText::sanitize),
    }
}

#[cfg(test)]
#[path = "item_decoder_test.rs"]
mod tests;
