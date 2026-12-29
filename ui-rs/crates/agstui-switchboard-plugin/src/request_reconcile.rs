use super::{ActiveSession, ApprovalDialog, DecisionKey, Display, RequestState, pending_for};
impl ApprovalDialog {
    pub(super) fn leave(&mut self) {
        if let Display::Showing { key, request, .. } = std::mem::take(&mut self.display) {
            self.parked.insert(key, request);
        }
        *self = Self {
            parked: std::mem::take(&mut self.parked),
            ..Self::default()
        };
    }
    // Only a paint can start the decision interval. A read in progress has no
    // authority to replace the visible document or its draft.
    pub(super) fn reconcile(
        &mut self,
        active: Option<&ActiveSession>,
        state: &crate::SwitchboardPluginState,
    ) {
        let Some(session) = active else {
            self.leave();
            return;
        };
        if let Display::Showing { key, request, .. } = &mut self.display {
            if key.target != session.target {
                self.leave();
            } else if let Some(reason) = state.take_refusal(key) {
                request.refuse(reason);
            }
        }
        let Some(slot) = session.approvals.as_ref() else {
            return;
        };
        let Some(items) = slot.fresh_items() else {
            return;
        };
        if session.approvals_paused() {
            return;
        }
        self.parked.retain(|key, request| {
            if key.target != session.target || items.contains(&request.offer) {
                return true;
            }
            request.end();
            false
        });
        if self.live_revision != session.live_revision {
            self.live_revision = session.live_revision;
            self.selected = None;
            if let Display::Showing { since, .. } = &mut self.display {
                *since = state.clock.as_ref().map_or(0, |now| now());
            }
        }
        let navigate = self.move_to.take();
        let mut index = navigate.unwrap_or(self.index);
        let mut previous_notice = None;
        if let Display::Showing {
            key,
            request,
            count,
            ..
        } = &mut self.display
        {
            if let Some(at) = items
                .iter()
                .position(|item| item.request_id() == key.request_id)
            {
                if navigate.is_none() {
                    index = at;
                }
                if index.min(items.len().saturating_sub(1)) == at
                    && items.get(at) == Some(&request.offer)
                {
                    self.index = at;
                    *count = items.len();
                    return;
                }
            } else {
                if request.refusal().is_some() && items.is_empty() {
                    return;
                }
                previous_notice = if pending_for(session, key).is_some() {
                    Some("Your answer to the last request isn't confirmed.")
                } else if !slot.terminally_decided.contains(&key.request_id) {
                    Some("Answered elsewhere.")
                } else {
                    None
                };
            }
        }
        index = index.min(items.len().saturating_sub(1));
        let Some(item) = items.get(index) else { return };
        if state.interaction().checking_approvals.as_ref() == Some(&session.target) {
            return;
        }
        self.leave();
        let current = DecisionKey {
            target: session.target.clone(),
            request_id: item.request_id().into(),
        };
        let request = self
            .parked
            .remove(&current)
            .filter(|request| request.offer == *item)
            .unwrap_or_else(|| Box::new(RequestState::new(item.clone())));
        *self = Self {
            parked: std::mem::take(&mut self.parked),
            display: Display::Showing {
                key: current,
                request,
                since: state.clock.as_ref().map_or(0, |now| now()),
                count: items.len(),
            },
            index,
            previous_notice,
            live_revision: session.live_revision,
            ..Self::default()
        };
    }
}
