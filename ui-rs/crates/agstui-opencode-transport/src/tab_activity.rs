//! Open tabs and visible picker rows sample activity independently. A route change invalidates an in-flight reply.
use crate::SwitchboardTransport;
use agentstudio_gateway_contract::{
    session_activity::{Activity, ActivityQuery, MAX_ACTIVITY_TARGETS},
    session_contract::SessionRef,
};
use std::{collections::HashMap, sync::Arc, time::Duration};

use crate::opencode_transport::TabActivity;
use agstui_driving_core::TabMark;
impl TabActivity {
    fn batch(&self) -> Vec<SessionRef> {
        if self.unsupported || self.disconnected || self.local.is_empty() {
            return vec![];
        }
        let take = self.local.len().min(MAX_ACTIVITY_TARGETS);
        self.local
            .iter()
            .cycle()
            .skip(self.next)
            .take(take)
            .cloned()
            .collect()
    }
}
impl SwitchboardTransport {
    pub fn background_marks(&self) -> HashMap<SessionRef, TabMark> {
        self.lock().tabs.marks.clone()
    }
    pub fn watch_tabs(&self, ids: &[String], front: Option<String>) -> bool {
        let mut state = self.lock();
        let front = front.as_deref().map(|id| state.selection.resolve(id));
        let local_machine = |machine: &str| {
            state.selection.machines.as_ref().is_some_and(|machines| {
                machines
                    .iter()
                    .any(|m| m.this_mac && m.machine_id == machine)
            })
        };
        let mut local = Vec::new();
        let mut marks = HashMap::new();
        let disconnected =
            state.connection.relay_closed()
                || state.attachment.as_ref().is_some_and(|a| {
                    !state.connection.live()
                        && self.listed_on(&state, &a.target.session_id).is_ok_and(
                            |(target, row)| target == a.target && local_machine(&row.machine_id),
                        )
                });
        for id in ids {
            let resolved = state.selection.resolve(id);
            if Some(&resolved) == front.as_ref() {
                continue;
            }
            let Ok((target, row)) = self.listed_on(&state, &resolved) else {
                continue;
            };
            if state.is_archived(&target) {
                continue;
            }
            let mark = if local_machine(&row.machine_id) {
                local.push(target.clone());
                if disconnected || state.tabs.unsupported {
                    TabMark::Unknown
                } else {
                    state
                        .tabs
                        .marks
                        .get(&target)
                        .copied()
                        .unwrap_or(TabMark::Unknown)
                }
            } else {
                TabMark::Elsewhere
            };
            marks.insert(target, mark);
        }
        if let Some(target) = local.iter().find(|target| {
            state.tabs.front.as_ref() == Some(&target.session_id)
                && state.chats.get(*target).is_some_and(|chat| chat.running())
        }) && !disconnected
            && !state.tabs.unsupported
        {
            marks.insert(target.clone(), TabMark::Running);
        }
        let tabs = &mut state.tabs;
        if tabs.front == front
            && tabs.local == local
            && tabs.marks == marks
            && tabs.disconnected == disconnected
        {
            return false;
        }
        tabs.front = front;
        tabs.marks = marks;
        tabs.local = local;
        tabs.disconnected = disconnected;
        tabs.revision = Arc::new(());
        tabs.wake.notify_one();
        true
    }
    pub async fn follow_tab_activity(&self) {
        let wake = self.lock().tabs.wake.clone();
        loop {
            wake.notified().await;
            loop {
                let (targets, revision) = {
                    let state = self.lock();
                    (state.tabs.batch(), state.tabs.revision.clone())
                };
                if targets.is_empty() {
                    break;
                }
                let query = ActivityQuery {
                    targets: targets.clone(),
                };
                let next = self
                    .clock
                    .sleep_until(self.clock.now().after(Duration::from_secs(4)));
                let timeout = self
                    .clock
                    .sleep_until(self.clock.now().after(Duration::from_secs(5)));
                let result = tokio::select! {
                    ()=timeout=>None,
                    result=self.backend.session_activity(query)=>result.ok()
                };
                let changed = {
                    let mut state = self.lock();
                    let crate::opencode_transport::Screen { tabs, chats, .. } = &mut *state;
                    if matches!(result, Some(None)) {
                        tabs.unsupported = true;
                        for mark in tabs.marks.values_mut() {
                            if *mark != TabMark::Elsewhere {
                                *mark = TabMark::Unknown;
                            }
                        }

                        drop(state);
                        self.notify_change();
                        break;
                    }
                    if !Arc::ptr_eq(&revision, &tabs.revision) {
                        break;
                    }
                    let rows = result.flatten().map(|reply| reply.rows).unwrap_or_default();
                    // Unknown also represents an unstarted read. If neither gateway
                    // slot finished, move both leaders behind their neighbours.
                    let completed = rows.iter().zip(&targets).rposition(|(row, target)| {
                        row.target == *target && row.activity != Activity::Unknown
                    });
                    tabs.next = (tabs.next + completed.map_or(2, |i| i + 1)) % tabs.local.len();
                    let mut changed = false;
                    for (index, target) in targets.iter().enumerate() {
                        let answer = rows
                            .get(index)
                            .filter(|r| r.target == *target)
                            .map_or(Activity::Unknown, |r| r.activity.clone().checked());
                        if let Some(mark) = tabs.marks.get_mut(target) {
                            let chat = chats.entry(target.clone()).or_default();
                            match &answer {
                                Activity::Running { turn_id, .. } => {
                                    if chat.start(turn_id) {
                                        self.emit(
                                            "session.execution.started",
                                            serde_json::json!({"sessionID":target.session_id}),
                                        );
                                    }
                                }
                                Activity::Unknown => chat.lose_link(),
                                Activity::Idle => {
                                    chat.lose_link();
                                    chat.idle();
                                }
                            }
                            let updated = mark.after(answer);
                            changed |= updated != *mark;
                            *mark = updated;
                        }
                    }
                    changed
                };
                if changed {
                    self.notify_change();
                }
                tokio::select! { ()=next=>{}, ()=wake.notified()=>{} }
            }
        }
    }
}

#[cfg(test)]
#[path = "tab_activity_test.rs"]
mod tests;

// A picker read never installs tab watches or changes execution state. The gateway
// authorizes each target. A missing answer remains unknown.
impl SwitchboardTransport {
    pub async fn picker_activity(
        &self,
        generation: u64,
        requested: Vec<SessionRef>,
    ) -> HashMap<SessionRef, TabMark> {
        use agstui_driving_core::SessionListViewState;
        let targets = {
            let screen = self.lock();
            let SessionListViewState::Loaded {
                sessions,
                generation: current,
                ..
            } = screen.core.session_list()
            else {
                return HashMap::new();
            };
            if *current != generation || screen.tabs.unsupported || screen.connection.relay_closed()
            {
                return HashMap::new();
            }
            let mut valid = Vec::new();
            for target in requested {
                if !valid.contains(&target)
                    && sessions.iter().any(|row| {
                        row.session_id == target.session_id
                            && row.endpoint.as_ref() == Some(&target.endpoint)
                            && row.session_state.as_deref() == Some("active")
                    })
                {
                    valid.push(target);
                    if valid.len() == MAX_ACTIVITY_TARGETS {
                        break;
                    }
                }
            }
            valid
        };
        let mut marks = HashMap::new();
        if !targets.is_empty() {
            // Allow the gateway to return partial results after its five-second deadline.
            let timeout = self
                .clock
                .sleep_until(self.clock.now().after(Duration::from_secs(7)));
            let query = ActivityQuery {
                targets: targets.clone(),
            };
            let reply = tokio::select! {
                ()=timeout=>None,
                result=self.backend.session_activity(query)=>result.ok().flatten()
            };
            for (index, target) in targets.iter().enumerate() {
                let mark = reply
                    .as_ref()
                    .and_then(|r| r.rows.get(index))
                    .filter(|row| row.target == *target)
                    .map_or(TabMark::Unknown, |row| {
                        TabMark::Unknown.after(row.activity.clone().checked())
                    });
                marks.insert(target.clone(), mark);
            }
        }
        marks
    }
}
