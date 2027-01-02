//! A return is staged off screen. Only the active follow can publish the complete cut.
use crate::{
    SwitchboardTransport, approval_routes::reserve_read, execution_record::ExecutionSignal,
    gateway_envelope::ROUTER_UNREACHABLE,
};
use agentstudio_gateway_contract::{
    local_approval_wire::{SessionApprovalsArguments, SessionApprovalsReply},
    observation_records::{EndReason, SessionObservation as Event, TranscriptEvent},
    session_contract::SessionRef,
};
use agstui_driving_core::{
    BackendError, ChatConnection, DriveEvent, LossCause, METADATA_CALL_BUDGET, ObservationStream,
};
use agstui_projection::{ProjectionNotice, SessionProjection, WindowDelta};
use futures_util::StreamExt;
use serde_json::json;
use std::sync::Arc;
use tokio::sync::Notify;

pub(crate) fn loss_cause(error: &BackendError) -> Option<LossCause> {
    match error {
        BackendError::Transport { message }
            if message == crate::gateway_envelope::CENTRAL_UNREACHABLE =>
        {
            Some(LossCause::Central)
        }
        _ if router_down(error) => Some(LossCause::Router),
        _ => None,
    }
}
pub(crate) fn router_down(error: &BackendError) -> bool {
    matches!(error,BackendError::Transport{message} if message==ROUTER_UNREACHABLE)
}

impl SwitchboardTransport {
    pub fn read_chat<R>(
        &self,
        read: impl FnOnce(
            &agstui_driving_core::DrivingCore,
            Option<&SessionProjection>,
            ChatConnection,
            u64,
            Option<&agstui_projection::ChatState>,
            Option<&SessionRef>,
        ) -> R,
    ) -> R {
        let state = self.lock();
        read(
            &state.core,
            state.attachment.as_ref().map(|a| &a.projection),
            state.connection,
            state.live_revision,
            state
                .focused
                .as_ref()
                .and_then(|target| state.chats.get(target)),
            state.focused.as_ref(),
        )
    }
    pub fn router_unreachable(&self) -> bool {
        matches!(
            self.connection(),
            ChatConnection::Lost {
                cause: LossCause::Router,
                ..
            }
        )
    }
    pub(crate) fn mark_router_down(&self, target: &SessionRef) {
        self.restart_after_loss(target, LossCause::Router);
    }
    pub(crate) fn mark_link_down(&self, target: &SessionRef) {
        self.restart_after_loss(target, LossCause::Link);
    }
    pub(crate) fn restart_after_loss(&self, target: &SessionRef, cause: LossCause) {
        let mut state = self.lock();
        if !state.connection.live()
            || state
                .attachment
                .as_ref()
                .is_none_or(|a| a.target != *target || a.projection.revoked())
        {
            return;
        }
        let generation = state.generation;
        state.connection.lose(self.clock.now_unix_ms(), cause);
        drop(state);
        let _ = self.apply_event(generation, Event::Ended(EndReason::Lost));
        self.retry_lost(target);
    }
    pub(crate) fn note_follow_failure(&self, generation: u64, error: &BackendError) {
        let Some(cause) = loss_cause(error) else {
            return;
        };
        let mut state = self.lock();
        if state.generation != generation || state.connection.relay_closed() {
            return;
        }
        state.connection.lose(self.clock.now_unix_ms(), cause);
        drop(state);
        let _ = self.apply_event(generation, Event::Ended(EndReason::Lost));
    }
    pub(crate) fn may_follow(&self, generation: u64, target: &SessionRef) -> Option<bool> {
        let state = self.lock();
        let a = state.attachment.as_ref()?;
        (!state.connection.relay_closed()
            && state.generation == generation
            && a.target == *target
            && !state.is_closed(target)
            && !state.is_archived(target)
            && !a.removed_from_directory)
            .then_some(a.projection.revoked() || !state.connection.live())
    }

    pub(crate) async fn restore_follow(
        &self,
        generation: u64,
        target: &SessionRef,
        stream: &mut ObservationStream,
        wake: &Arc<Notify>,
        baseline: Option<agentstudio_gateway_contract::session_read_wire::ReadPageReply>,
    ) -> Result<(), String> {
        let (revision, was_revoked) = {
            let mut state = self.lock();
            if state.generation != generation
                || state.focused.as_ref() != Some(target)
                || state.connection.relay_closed()
            {
                return Err("session changed".into());
            }
            state.connection.returning(self.clock.now_unix_ms());
            state.focus_revision = Default::default();
            (
                state.focus_revision.clone(),
                state
                    .attachment
                    .as_ref()
                    .is_some_and(|a| a.projection.revoked()),
            )
        };
        self.notify_change();
        let (mut projection, ticket, args) =
            SessionProjection::open(target.clone(), generation, self.limits)
                .map_err(|e| e.to_string())?;
        let mut events = ReturnEvents {
            source: self,
            stream,
            generation,
            projection: &mut projection,
            approvals_changed: false,
            replayed_end: None,
        };
        let clock = self.clock.as_ref();
        let snapshot = clock.sleep_until(clock.now().after(METADATA_CALL_BUDGET));
        tokio::pin!(snapshot);
        loop {
            let complete = tokio::select! {biased; ()=&mut snapshot=>return Err("snapshot timed out".into()), item=events.receive()=>item?};
            if complete {
                break;
            }
        }
        let page = match baseline {
            Some(page) => page,
            None => {
                events
                    .during(METADATA_CALL_BUDGET, self.backend.read_page(args))
                    .await?
            }
        };
        let delta = events
            .projection
            .publish(ticket.clone(), page)
            .map_err(|e| e.to_string())?;
        if !matches!(
            delta,
            WindowDelta::Replaced { .. }
                | WindowDelta::Notice(ProjectionNotice::MessageTooLarge { .. })
        ) || events.projection.approvals_fenced()
        {
            return Err("missing baseline".into());
        }
        let approval = events.requests(target).await?;
        let replayed_end = events.replayed_end.take();
        let mut state = self.lock();
        if state.generation != generation
            || !Arc::ptr_eq(&revision, &state.focus_revision)
            || state.focused.as_ref() != Some(target)
            || !matches!(state.connection, ChatConnection::Returning { .. })
            || state.is_closed(target)
            || state.is_archived(target)
            || state.attachment.as_ref().is_none_or(|a| {
                a.target != *target
                    || a.removed_from_directory
                    || a.projection.revoked() != was_revoked
            })
        {
            return Err("superseded return".into());
        }
        use agentstudio_gateway_contract::session_read_wire::SessionPosition;
        let restarted = matches!((state.attachment.as_ref().and_then(|a|a.projection.as_of()), projection.as_of()),
            (Some(SessionPosition::InMemoryRun{router_run_id:old,..}),Some(SessionPosition::InMemoryRun{router_run_id:new,..})) if old!=new);
        let waiting = state
            .core
            .approvals(target)
            .and_then(|slot| slot.fresh_items())
            .is_some_and(|items| !items.is_empty());
        if restarted
            && waiting
            && projection.running_turn_id().is_none()
            && matches!(&approval,SessionApprovalsReply::Ready{items} if items.is_empty())
        {
            state.selection.stopped_request = Some(target.clone());
        }
        state
            .selection
            .choices
            .apply(agstui_driving_core::session_choices::SessionChoicesEvent::ConnectionLost);
        let (_, _, read) =
            reserve_read(&mut state, target.clone()).map_err(|_| "list not admitted")?;
        state.core.apply(DriveEvent::ApprovalsAnswered {
            target: target.clone(),
            generation: read,
            reply: approval,
        });
        let a = state.attachment.as_mut().ok_or("detached")?;
        a.abandon_page();
        let shown = crate::missed_messages::ShownMessages::of(a);
        let kept_place = projection.retain_reading_window(&mut a.projection);
        let continuous =
            !was_revoked && (kept_place || shown.continues(&a.projection, &projection));
        if !continuous {
            a.forget_first_page();
            a.cursors.clear();
        }
        let no_account_event = projection.account_event_revision() == 0;
        projection.continue_account_history(&a.projection);
        let confirm_account=no_account_event && !matches!(projection.account_switch_state,
            agentstudio_gateway_contract::session_commands_ext_wire::SessionAccountSwitchState::Idle);
        let event_revision = projection.account_event_revision();
        a.return_options = Default::default();
        a.projection = projection;
        a.labels.usage = crate::usage_readings::UsageWindow::read(&a.projection);
        if !kept_place {
            a.record_older_edge(&ticket);
        }
        a.labels.pending_rows.take();
        a.unavailable_reason = None;
        if continuous {
            shown.emit_missed(self, a);
        } else {
            a.replace_history = true;
        }
        a.replayed_end = replayed_end;
        a.approval_wake = Some(std::sync::Arc::downgrade(wake));
        a.pending_approval_read = None;
        self.update_tool_activity(a, ChatConnection::Live);
        let running = a.projection.running_turn_id().is_some();
        // A read from before the break cannot settle choices for this return.
        state.selection.choices_read = Default::default();
        state.connection.restored();
        state.live_revision = state.live_revision.wrapping_add(1);
        let live_revision = state.live_revision;
        self.track_execution(
            &mut state,
            &target.session_id,
            ExecutionSignal::SnapshotSettled { running },
        );
        drop(state);
        self.emit(
            "switchboard.observation.restored",
            json!({"sessionID":target.session_id}),
        );
        self.notify_change();
        self.start_status_worker(true);
        let owner = self.clone();
        let chat = target.clone();
        tokio::spawn(async move {
            let _ = tokio::join!(
                owner.catchup_sessions(),
                owner.return_choices(chat.clone(), revision),
                async {
                    if confirm_account {
                        owner
                            .confirm_returned_account(chat.clone(), live_revision, event_revision)
                            .await;
                    }
                }
            );
        });
        Ok(())
    }
    /// Consume the already published replacement through the store's ordinary page request.
    pub fn take_history_replacement(&self, id: &str) -> bool {
        let mut state = self.lock();
        if !state.connection.live() {
            return false;
        }
        let Some(a) = state
            .attachment
            .as_mut()
            .filter(|a| a.target.session_id == id && !a.projection.revoked())
        else {
            return false;
        };
        if !std::mem::take(&mut a.replace_history) {
            return false;
        }
        a.jump_published = !a.projection.newest_too_large();
        true
    }
}

struct ReturnEvents<'a> {
    source: &'a SwitchboardTransport,
    stream: &'a mut ObservationStream,
    generation: u64,
    projection: &'a mut SessionProjection,
    approvals_changed: bool,
    replayed_end: Option<crate::execution_record::ReplayedEnd>,
}
impl ReturnEvents<'_> {
    async fn receive(&mut self) -> Result<bool, String> {
        let event = self
            .stream
            .next()
            .await
            .ok_or("follow closed")?
            .map_err(|e| self.failure(e))?;
        match &event {
            Event::Ended(EndReason::NotAdmitted) => {
                self.source.apply_event(self.generation, event)?;
                return Err("revoked".into());
            }
            Event::Ended(_) | Event::Gap { .. } | Event::Result { .. } => {
                return Err("follow interrupted".into());
            }
            Event::History { record, .. }
                if matches!(record.event, TranscriptEvent::SessionItem { .. }) =>
            {
                return Ok(false);
            }
            Event::Live { record, .. }
                if matches!(record.event, TranscriptEvent::ApprovalsChanged) =>
            {
                self.approvals_changed = true
            }
            _ => {}
        }
        let cut = matches!(event, Event::SnapshotEnd(_));
        let baseline = matches!(&event,Event::History{record,..}|Event::Live{record,..} if matches!(record.event,TranscriptEvent::TurnBaseline{..}));
        let delta = self
            .projection
            .apply_observation(self.generation, event)
            .map_err(|e| e.to_string())?;
        if !baseline
            && let ExecutionSignal::Replayed(outcome) =
                ExecutionSignal::of(&delta, false, self.projection.running_turn_id().is_some())
        {
            self.replayed_end = Some(crate::execution_record::ReplayedEnd(outcome));
        }
        Ok(cut)
    }
    async fn requests(&mut self, target: &SessionRef) -> Result<SessionApprovalsReply, String> {
        let clock = self.source.clock.as_ref();
        let limit = clock.sleep_until(clock.now().after(crate::approval_reads::REQUEST_WAIT));
        tokio::pin!(limit);
        let unreadable = || SessionApprovalsReply::Unavailable {
            reason: "Requests not readable".into(),
        };
        'refresh: loop {
            self.approvals_changed = false;
            let read = self
                .source
                .backend
                .list_approvals(SessionApprovalsArguments {
                    target: target.clone(),
                });
            tokio::pin!(read);
            loop {
                tokio::select! {
                    biased;
                    ()=&mut limit=>return Ok(unreadable()),
                    event=self.receive()=>{
                        event?;
                        if self.projection.approvals_fenced(){return Err("missing baseline".into());}
                    }
                    reply=&mut read=>{
                        if self.approvals_changed {continue 'refresh;}
                        return Ok(reply.unwrap_or_else(|_|unreadable()));
                    }
                }
            }
        }
    }
    fn failure(&self, e: BackendError) -> String {
        self.source.note_follow_failure(self.generation, &e);
        e.to_string()
    }
    async fn during<T>(
        &mut self,
        budget: std::time::Duration,
        read: impl Future<Output = Result<T, BackendError>>,
    ) -> Result<T, String> {
        let clock = self.source.clock.as_ref();
        let deadline = clock.sleep_until(clock.now().after(budget));
        tokio::pin!(read, deadline);
        loop {
            tokio::select! {
                biased;
                ()=&mut deadline=>return Err("recovery read timed out".into()),
                event=self.receive()=>{event?;}
                result=&mut read=>return result.map_err(|e|self.failure(e))
            }
        }
    }
}

impl SwitchboardTransport {
    pub fn recovery_notice(&self) -> Option<String> {
        let screen = self.lock();
        let target = screen.focused.as_ref()?;
        let selection = &screen.selection;
        let mut lines = Vec::new();
        if selection.stopped_request.as_ref() == Some(target) {
            lines.push("The Router was restarted. This command stopped; ask again.");
        }
        if let Some(agstui_projection::ChatTurn::Ended {
            outcome: agstui_projection::ExecutionOutcome::Failed { message },
            ..
        }) = screen.chats.get(target).map(|chat| chat.turn())
        {
            lines.push(*message);
        }
        if selection.stale_report()
            && let Some(label) = selection.last_known.get(target)
        {
            lines.push(label.as_str());
        }
        (!lines.is_empty()).then(|| lines.join(" · "))
    }
}
