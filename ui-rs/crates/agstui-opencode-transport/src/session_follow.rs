//! Keep one watch on the active session. Only a sustained return resets the backoff.
use super::{
    Cursor, Duration, EndReason, Event, METADATA_CALL_BUDGET, StreamExt, SwitchboardTransport,
};
use agentstudio_gateway_contract::session_contract::SessionRef;
use agstui_driving_core::run_with_budget;
use tokio::sync::watch;

impl SwitchboardTransport {
    pub(super) async fn follow_sessions(
        &self,
        mut updates: watch::Receiver<Option<(u64, SessionRef)>>,
    ) -> Result<(), String> {
        while updates.changed().await.is_ok() {
            let mut next = updates.borrow_and_update().clone();
            let mut pause = 1;
            while let Some((generation, target)) = next.take() {
                // A baseline alone is not a stable connection. A peer may
                // accept every follow and immediately close it again.
                let mut live_since = None;
                let Some(retrying) = self.may_follow(generation, &target) else {
                    break;
                };
                tokio::select! {
                    biased;
                    _ = updates.changed() => {
                        next = updates.borrow_and_update().clone();
                        pause = 1;
                        continue;
                    }
                    _ = self.observe_session(generation, target.clone(), retrying, &mut live_since) => {},
                };
                let Some(_) = self.may_follow(generation, &target) else {
                    break;
                };
                if !matches!(
                    self.connection(),
                    agstui_driving_core::ChatConnection::Lost { .. }
                ) {
                    self.apply_event(generation, Event::Ended(EndReason::Lost))?;
                }
                if !retrying
                    || live_since.is_some_and(|start| {
                        self.clock.now() >= start.after(Duration::from_secs(30))
                    })
                {
                    pause = 1
                }
                let deadline = self.clock.now().after(Duration::from_secs(pause));
                tokio::select! {
                    _ = updates.changed() => {
                        next = updates.borrow_and_update().clone();
                        pause = 1;
                    }
                    () = self.clock.sleep_until(deadline) => {
                        pause = (2 * pause).min(30);
                        next = Some((generation, target));
                    }
                }
            }
        }
        Ok(())
    }
    // A partial or failed list cannot prove removal. Only ask for another
    // admission while this same attachment is still on screen.
    async fn check_membership(&self, generation: u64, target: &SessionRef) -> Result<(), String> {
        if self.with_projection(|p| p.revoked()) != Some(true) {
            return Ok(());
        }
        self.refresh_sessions().await;
        let mut state = self.lock();
        if state.generation != generation || state.focused.as_ref() != Some(target) {
            return Err("session changed".into());
        }
        if let agstui_driving_core::SessionListViewState::Loaded {
            sessions,
            partial: false,
            ..
        } = state.core.session_list()
            && !sessions.iter().any(|row| {
                row.session_id == target.session_id
                    && row.endpoint.as_ref() == Some(&target.endpoint)
            })
            && let Some(a) = state.attachment.as_mut()
            && a.projection.revoked()
        {
            a.removed_from_directory = true;
            drop(state);
            self.notify_change();
            return Err("session removed".into());
        }
        Ok(())
    }

    async fn observe_session(
        &self,
        generation: u64,
        target: SessionRef,
        retrying: bool,
        live_since: &mut Option<agentstudio_link_core::LinkInstant>,
    ) -> Result<(), String> {
        self.check_membership(generation, &target).await?;
        let mut stream = run_with_budget(
            self.clock.as_ref(),
            METADATA_CALL_BUDGET,
            self.backend.observe(target.clone()),
        )
        .await
        .map_err(|e| {
            self.note_follow_failure(generation, &e);
            e.to_string()
        })?;

        // The subscription owns this reader. Switching sessions or losing
        // the stream drops its in-flight request along with the follow.
        let wake = std::sync::Arc::new(tokio::sync::Notify::new());
        if retrying {
            self.restore_follow(generation, &target, &mut stream, &wake)
                .await?;
        }
        *live_since = Some(self.clock.now());
        let reader = self.follow_approvals(generation, &wake);
        tokio::pin!(reader);
        while let Some(item) = tokio::select! {
            biased;
            () = &mut reader => None,
            item = stream.next() => item,
        } {
            match item.map_err(|e| {
                self.note_follow_failure(generation, &e);
                e.to_string()
            })? {
                gap @ Event::Gap { .. } => return self.apply_event(generation, gap),
                Event::Result { epoch, records, .. } => {
                    for record in records {
                        self.apply_event(
                            generation,
                            Event::Live {
                                cursor: Cursor {
                                    epoch,
                                    sequence: record.sequence,
                                },
                                record,
                            },
                        )?;
                    }
                    return self.apply_event(generation, Event::Ended(EndReason::Completed));
                }
                Event::Ended(reason) => {
                    if !matches!(reason, EndReason::Lost | EndReason::NotAdmitted) {
                        self.apply_event(generation, Event::Ended(EndReason::Lost))?;
                    }
                    return self.apply_event(generation, Event::Ended(reason));
                }
                Event::SnapshotEnd(cursor) => {
                    self.apply_event(generation, Event::SnapshotEnd(cursor))?;
                    let mut state = self.lock();
                    if state.generation == generation
                        && let Some(a) = state.attachment.as_mut()
                    {
                        a.pending_approval_read = None;
                        a.approval_wake = Some(std::sync::Arc::downgrade(&wake));
                        if !a.projection.approvals_fenced() {
                            a.queue_approval_refresh();
                        }
                    }
                }
                observation => {
                    self.apply_event(generation, observation)?;
                    // A gap in the transcript needs a new cut even if the socket is open.
                    // A lagged UI receiver or a trimmed search window does not.
                    if self.with_projection(|p| p.needs_fresh_cut()) == Some(true) {
                        return Err("transcript needs a fresh cut".into());
                    }
                }
            }
        }
        Ok(())
    }
}
