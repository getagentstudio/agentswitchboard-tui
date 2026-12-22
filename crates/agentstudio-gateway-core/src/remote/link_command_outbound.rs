//! Bytes held for live commands, their link frames and the injected-clock ticker.
use super::link_command_views::{CommandView, DrivingTool};
use crate::session::command_requests::{stage_arguments, status_arguments};
use agentstudio_link_core::{CallStep, ContentFingerprint, OutboundCall};
use agentstudio_link_core::{GatewayCommand, LinkClock};
use agentstudio_link_wire::{
    CommandArguments, CommandCall, CommandCallKind, CommandPiece, ConnectionNumber,
    SessionRef as LinkSessionRef, StagePieceBytes,
};
use serde_json::Value;
use std::{
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::sync::watch;

/// What one live command holds here until it ends.
pub(super) struct HeldCommand {
    pub(super) session: LinkSessionRef,
    pub(super) tool: DrivingTool,
    /// The request's digest: a repeat with another request is refused (R42). `None` for a
    /// command only asked about here, whose request this gateway never held: any request
    /// repeating its id is refused.
    pub(super) fingerprint: Option<ContentFingerprint>,
    pub(super) inline_arguments: Vec<u8>,
    /// The begin manifest and the body, for a prompt sent in pieces.
    pub(super) staged: Option<(Vec<u8>, Arc<str>)>,
    /// The prompt's text, given back to the composer when the machine says so (R44).
    pub(super) prompt_text: Option<Arc<str>>,
    pub(super) text_returned: bool,
    pub(super) router_reply: Option<Value>,
    pub(super) view: watch::Sender<CommandView>,
}

impl HeldCommand {
    pub(super) fn bytes(&self) -> usize {
        let staged_bytes = self
            .staged
            .as_ref()
            .map_or(0, |(manifest, body)| manifest.len() + body.len());
        let separate_text = self.prompt_text.as_ref().filter(|text| {
            self.staged
                .as_ref()
                .is_none_or(|(_, body)| !Arc::ptr_eq(text, body))
        });
        self.inline_arguments.len() + staged_bytes + separate_text.map_or(0, |text| text.len())
    }
}

/// The link command for one outbound call, from what its command holds.
pub(super) fn outbound_command(
    connection: ConnectionNumber,
    outbound: &OutboundCall,
    held: &HeldCommand,
) -> Option<GatewayCommand> {
    let (kind, arguments) = match &outbound.step {
        CallStep::Submit => (CommandCallKind::Submit, held.inline_arguments.clone()),
        CallStep::Interrupt => (CommandCallKind::Interrupt, held.inline_arguments.clone()),
        CallStep::BodyRange => (CommandCallKind::BodyRange, held.inline_arguments.clone()),
        CallStep::Status => (
            CommandCallKind::Status,
            status_arguments(outbound.command_id.0),
        ),
        CallStep::StageBegin { .. } => {
            (CommandCallKind::StageBegin, held.staged.as_ref()?.0.clone())
        }
        CallStep::StageFinalize { stage_id } => {
            (CommandCallKind::StageFinalize, stage_arguments(stage_id))
        }
        CallStep::StageCancel { stage_id } => {
            (CommandCallKind::StageCancel, stage_arguments(stage_id))
        }
        CallStep::StagePiece {
            stage_id,
            stage_seq,
            offset,
            len,
        } => {
            let body = &held.staged.as_ref()?.1;
            let piece = body.as_bytes().get(*offset..offset + len)?.to_vec();
            return Some(GatewayCommand::SendCommandPiece {
                connection,
                piece: CommandPiece {
                    request_id: outbound.call,
                    session: outbound.session.clone(),
                    stage_id: stage_id.clone(),
                    stage_seq: *stage_seq,
                    payload: StagePieceBytes::new(piece)?,
                },
            });
        }
    };
    Some(GatewayCommand::SendCommandCall {
        connection,
        call: CommandCall {
            request_id: outbound.call,
            session: held.session.clone(),
            kind,
            arguments: CommandArguments::new(arguments)?,
        },
    })
}

/// The receiver closes when the owner goes away, including while idle.
pub(super) async fn tick_while_live<T>(
    owner: Weak<T>,
    clock: Arc<dyn LinkClock>,
    mut live: watch::Receiver<()>,
    tick: fn(&T) -> bool,
) {
    const TICK: Duration = Duration::from_millis(250);
    loop {
        let Some(active) = owner.upgrade().map(|owner| tick(&owner)) else {
            return;
        };
        if active {
            clock.sleep_until(clock.now().after(TICK)).await;
        } else if live.changed().await.is_err() {
            return;
        }
    }
}
