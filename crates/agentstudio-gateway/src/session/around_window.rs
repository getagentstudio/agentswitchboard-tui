//! The page around a search hit (`R37`, `V14`): the hit's whole message always, then its
//! nearest newer and older whole messages while the message and byte bounds allow. A context
//! page never answers without its hit.

use agentstudio_gateway_contract::observation_records::RawRouterItem;

use super::{
    message_assembler::{
        AssemblyGoal, AssemblyLimits, AssemblyOutcome, ItemsOutOfOrder, MessageAssembler,
    },
    router_item_view::ViewedItem,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AroundMessages {
    /// Whole messages oldest first, the hit's message among them.
    pub messages: Vec<Vec<RawRouterItem>>,
    /// The window held older whole messages the bounds left out.
    pub older_left_out: bool,
    /// The window held newer whole messages the bounds left out.
    pub newer_left_out: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AroundOutcome {
    Assembled(AroundMessages),
    /// The hit's own message is larger than the byte bound; none of it is sent.
    HitTooLarge {
        needed_bytes: u64,
    },
    /// The window does not hold the hit's item.
    HitMissing,
}

/// One whole message of the window: its items oldest first, its bytes, whether it holds the hit.
struct WindowMessage {
    items: Vec<RawRouterItem>,
    bytes: u64,
    holds_hit: bool,
}

/// Assemble the source's window (whole messages, items oldest first) around `hit_item_id`.
pub fn assemble_around(
    window_oldest_first: Vec<ViewedItem>,
    hit_item_id: &str,
    limits: AssemblyLimits,
) -> Result<AroundOutcome, ItemsOutOfOrder> {
    let messages = whole_messages(window_oldest_first, hit_item_id)?;
    let Some(hit_at) = messages.iter().position(|message| message.holds_hit) else {
        return Ok(AroundOutcome::HitMissing);
    };
    let Some(hit) = messages.get(hit_at) else {
        return Ok(AroundOutcome::HitMissing);
    };
    if hit.bytes > limits.byte_limit {
        return Ok(AroundOutcome::HitTooLarge {
            needed_bytes: hit.bytes,
        });
    }
    let fits = |count: u32, bytes: u64, next: Option<&WindowMessage>| {
        next.filter(|message| {
            count < limits.message_limit && bytes + message.bytes <= limits.byte_limit
        })
        .map(|message| message.bytes)
    };
    let (mut oldest, mut newest) = (hit_at, hit_at);
    let mut count = 1_u32;
    let mut bytes = hit.bytes;
    // Newer and older neighbours in turn, nearest first, so both sides fill evenly.
    loop {
        let mut grew = false;
        if let Some(size) = fits(count, bytes, messages.get(newest + 1)) {
            newest += 1;
            count += 1;
            bytes += size;
            grew = true;
        }
        if let Some(size) = oldest
            .checked_sub(1)
            .and_then(|older| fits(count, bytes, messages.get(older)))
        {
            oldest -= 1;
            count += 1;
            bytes += size;
            grew = true;
        }
        if !grew {
            break;
        }
    }
    let newer_left_out = newest + 1 < messages.len();
    Ok(AroundOutcome::Assembled(AroundMessages {
        messages: messages
            .into_iter()
            .skip(oldest)
            .take(newest - oldest + 1)
            .map(|message| message.items)
            .collect(),
        older_left_out: oldest > 0,
        newer_left_out,
    }))
}

/// Group the window into whole messages, oldest first, the way every page groups them.
fn whole_messages(
    window_oldest_first: Vec<ViewedItem>,
    hit_item_id: &str,
) -> Result<Vec<WindowMessage>, ItemsOutOfOrder> {
    let unbounded = AssemblyLimits {
        message_limit: u32::MAX,
        byte_limit: u64::MAX,
    };
    let mut assembler = MessageAssembler::new(unbounded, AssemblyGoal::NewestMessages);
    for item in window_oldest_first.into_iter().rev() {
        assembler.push_older(item)?;
    }
    assembler.history_exhausted();
    let AssemblyOutcome::Assembled(assembled) = assembler.finish() else {
        return Ok(Vec::new());
    };
    Ok(assembled
        .messages
        .into_iter()
        .map(|items| WindowMessage {
            bytes: items.iter().map(|item| item.byte_len() as u64).sum(),
            holds_hit: items.iter().any(|item| {
                ViewedItem::read(item.clone()).is_ok_and(|viewed| viewed.view.id == hit_item_id)
            }),
            items,
        })
        .collect())
}

#[cfg(test)]
#[path = "around_window_test.rs"]
mod tests;
