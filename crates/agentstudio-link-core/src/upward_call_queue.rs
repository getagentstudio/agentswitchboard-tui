//! The upward order of command calls (R49): every queued call is taken by
//! rank, then by when it was queued, so an interrupt or a status question is
//! never behind a prompt or an upload's piece, and calls of one rank keep
//! their order.

use std::collections::BTreeMap;

use agentstudio_link_wire::wire_messages::MAX_SESSION_ID_BYTES;
use agentstudio_link_wire::{CommandPriority, MAX_STAGE_ID_BYTES, SessionRef};

use crate::command_call_types::{CallStep, CommandId};

/// One call waiting its turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedCall {
    pub command_id: CommandId,
    pub session: SessionRef,
    pub step: CallStep,
}

/// Tracked memory per queued call: its map key and entry, plus the longest
/// session id and stage id it may hold.
pub const QUEUED_CALL_RECORD_BYTES: usize = std::mem::size_of::<(CommandPriority, u64)>()
    + std::mem::size_of::<QueuedCall>()
    + MAX_SESSION_ID_BYTES
    + MAX_STAGE_ID_BYTES;

#[derive(Clone, Debug, Default)]
pub struct UpwardCallQueue {
    entries: BTreeMap<(CommandPriority, u64), QueuedCall>,
    next_seq: u64,
}

impl UpwardCallQueue {
    pub fn new() -> Self {
        Self::default()
    }

    /// Queues a call behind every call of its rank.
    pub fn push(&mut self, queued: QueuedCall) {
        let key = (queued.step.priority(), self.next_seq);
        self.next_seq += 1;
        self.entries.insert(key, queued);
    }

    /// Takes the most urgent call, the oldest of its rank.
    pub fn pop_next(&mut self) -> Option<QueuedCall> {
        self.entries.pop_first().map(|(_, queued)| queued)
    }

    /// The rank of the call `pop_next` would take.
    pub fn next_priority(&self) -> Option<CommandPriority> {
        self.entries.keys().next().map(|(priority, _)| *priority)
    }

    /// True while a call of this command matching `is_step` is queued.
    pub fn holds(&self, command_id: CommandId, is_step: impl Fn(&CallStep) -> bool) -> bool {
        self.entries
            .values()
            .any(|queued| queued.command_id == command_id && is_step(&queued.step))
    }

    /// Drops every queued call of this command matching `is_step`; returns
    /// how many were dropped.
    pub fn remove(&mut self, command_id: CommandId, is_step: impl Fn(&CallStep) -> bool) -> usize {
        let before = self.entries.len();
        self.entries
            .retain(|_, queued| !(queued.command_id == command_id && is_step(&queued.step)));
        before - self.entries.len()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn tracked_bytes(&self) -> usize {
        self.entries.len() * QUEUED_CALL_RECORD_BYTES
    }
}

#[cfg(test)]
#[path = "upward_call_queue_test.rs"]
mod upward_call_queue_test;
