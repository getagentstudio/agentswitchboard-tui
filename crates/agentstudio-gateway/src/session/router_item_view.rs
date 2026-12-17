//! The few Router `Item` fields the Gateway reads to assemble whole messages. The item itself
//! travels unchanged; this view only decides which message an item belongs to.

use agentstudio_gateway_contract::{
    observation_records::RawRouterItem, session_read_wire::DecimalPosition,
};
use serde::Deserialize;

/// Which message an item belongs to.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum MessageKey {
    /// A user item or session notice is its own message.
    Item(String),
    /// Assistant items of one group make one message.
    AssistantGroup(String),
}

/// How an item joins a message.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MessageMembership {
    /// The item belongs to this message, whose first item sits at `start`.
    Member { key: MessageKey, start: u64 },
    /// A usage reading joins the assistant message just older than it.
    JoinsOlderAssistant,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RouterItemView {
    pub id: String,
    pub order: u64,
    pub membership: MessageMembership,
    pub byte_len: usize,
}

#[derive(Debug, thiserror::Error, Eq, PartialEq)]
#[error("Router item does not carry a readable id, order or body kind")]
pub struct UnreadableRouterItem;

#[derive(Deserialize)]
struct ItemHead {
    id: String,
    order: DecimalPosition,
    body: BodyHead,
}

#[derive(Deserialize)]
struct BodyHead {
    kind: String,
    #[serde(default)]
    group: Option<GroupHead>,
    #[serde(default)]
    body: Option<KindHead>,
}

#[derive(Deserialize)]
struct GroupHead {
    id: String,
    order: DecimalPosition,
}

#[derive(Deserialize)]
struct KindHead {
    kind: String,
}

impl RouterItemView {
    pub fn read(item: &RawRouterItem) -> Result<Self, UnreadableRouterItem> {
        let head: ItemHead =
            serde_json::from_str(item.as_str()).map_err(|_| UnreadableRouterItem)?;
        let order = head.order.0;
        let membership = match (head.body.kind.as_str(), head.body.group) {
            ("assistant", Some(group)) => MessageMembership::Member {
                key: MessageKey::AssistantGroup(group.id),
                start: group.order.0.min(order),
            },
            ("assistant", None) => return Err(UnreadableRouterItem),
            ("session", _)
                if head
                    .body
                    .body
                    .as_ref()
                    .is_some_and(|body| body.kind == "usage") =>
            {
                MessageMembership::JoinsOlderAssistant
            }
            // User items, session notices and any later body kind stand as their own message.
            _ => MessageMembership::Member {
                key: MessageKey::Item(head.id.clone()),
                start: order,
            },
        };
        Ok(Self {
            id: head.id,
            order,
            membership,
            byte_len: item.byte_len(),
        })
    }
}

/// A Router item with the view the Gateway read from it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ViewedItem {
    pub item: RawRouterItem,
    pub view: RouterItemView,
}

impl ViewedItem {
    pub fn read(item: RawRouterItem) -> Result<Self, UnreadableRouterItem> {
        let view = RouterItemView::read(&item)?;
        Ok(Self { item, view })
    }
}
