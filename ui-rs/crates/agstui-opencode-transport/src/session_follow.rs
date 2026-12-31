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
            let mut renewing = false;
            while let Some((generation, target)) = next.take() {
                // A baseline alone is not a stable connection. A peer may
                // accept every follow and immediately close it again.
                let mut live_since = None;
                let Some(retrying) = self.may_follow(generation, &target) else {
                    break;
                };
                let silent = std::mem::take(&mut renewing);
                let stopped = tokio::select! {
                    biased;
                    _ = updates.changed() => {
                        next = updates.borrow_and_update().clone();
                        pause = 1;
                        continue;
                    }
                    result = self.observe_session(generation, target.clone(), retrying, silent, &mut live_since) => result.unwrap_or(false),
                };
                if stopped && self.may_follow(generation, &target) == Some(false) {
                    renewing = true;
                    next = Some((generation, target));
                    continue;
                }
                let Some(_) = self.may_follow(generation, &target) else {
                    break;
                };
                if !matches!(
                    self.connection(),
                    agstui_driving_core::ChatConnection::Lost { .. }
                ) {
                    self.apply_event(generation, Event::Ended(EndReason::Lost))?;
                }
                if (!retrying && !silent)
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
        // R72: only daemon revocation warrants a complete walk. Neither cached nor
        // partial rows prove loss of membership (R54).
        if !self.verify_membership().await {
            return Err("membership unknown".into());
        }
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
        silent: bool,
        live_since: &mut Option<agentstudio_link_core::LinkInstant>,
    ) -> Result<bool, String> {
        self.check_membership(generation, &target).await?;
        if silent {
            let mut state = self.lock();
            if state.generation != generation || !state.connection.live() {
                return Err("renewal superseded".into());
            }
            state.connection.returning(self.clock.now_unix_ms());
            drop(state);
            self.notify_change();
        }
        let wake = std::sync::Arc::new(tokio::sync::Notify::new());
        let subscribe = async {
            let returning = retrying || silent;
            let read = async {
                if returning {
                    use agentstudio_gateway_contract::session_read_wire::{
                        PageSelector, ReadPageArguments,
                    };
                    self.backend
                        .observe_return(ReadPageArguments {
                            target: target.clone(),
                            selector: PageSelector::Newest,
                            message_limit: self.limits.page_message_limit(),
                            max_bytes: self.limits.page_max_bytes(),
                        })
                        .await
                } else {
                    self.backend
                        .observe(target.clone())
                        .await
                        .map(|stream| (stream, None))
                }
            };
            let (mut stream, baseline) =
                run_with_budget(self.clock.as_ref(), METADATA_CALL_BUDGET, read)
                    .await
                    .map_err(|e| {
                        self.note_follow_failure(generation, &e);
                        e.to_string()
                    })?;

            if retrying || silent {
                self.restore_follow(generation, &target, &mut stream, &wake, baseline)
                    .await?;
            }
            Ok::<_, String>(stream)
        };
        let mut stream = if silent {
            let until = self.clock.now().after(Duration::from_secs(2));
            tokio::select! {biased; ()=self.clock.sleep_until(until)=>return Err("renewal timed out".into()), result=subscribe=>result?}
        } else {
            subscribe.await?
        };
        let started = self.clock.now();
        *live_since = Some(started);
        let mut established = retrying || silent;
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
                gap @ Event::Gap { .. } => {
                    return self.apply_event(generation, gap).map(|()| false);
                }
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
                    return self
                        .apply_event(generation, Event::Ended(EndReason::Completed))
                        .map(|()| false);
                }
                Event::Ended(EndReason::Stop)
                    if established
                        && (!silent
                            || self.clock.now() >= started.after(Duration::from_secs(2))) =>
                {
                    return Ok(true);
                }
                Event::Ended(reason) => {
                    if !matches!(reason, EndReason::Lost | EndReason::NotAdmitted) {
                        self.apply_event(generation, Event::Ended(EndReason::Lost))?;
                    }
                    return self
                        .apply_event(generation, Event::Ended(reason))
                        .map(|()| false);
                }
                Event::SnapshotEnd(cursor) => {
                    established = true;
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
        Ok(false)
    }
}
