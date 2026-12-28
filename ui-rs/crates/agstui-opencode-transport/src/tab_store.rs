//! Paint the vendor's indicators in the local store. No marker goes over the relay.
use crate::TabMark;
use adapter_api::generated::V2Event;
use opencode_store::{Data, SessionStatus};
use serde_json::json;
use std::collections::HashMap;

#[derive(Default)]
pub struct TabStore {
    painted: HashMap<String, TabMark>,
    decorated: HashMap<String, String>,
}
impl TabStore {
    pub fn paint(&mut self, data: &Data, marks: HashMap<String, TabMark>) {
        for (id, old) in &self.painted {
            if *old == TabMark::Waiting && marks.get(id) != Some(old) {
                attention(data, id, false);
            }
            if !marks.contains_key(id)
                && let Some(mut info) = data.read(|s| s.session(id).cloned())
            {
                let mut changed = false;
                if let Some(original) = self.decorated.remove(id)
                    && info.title == Some(format!("? {original}"))
                {
                    info.title = Some(original);
                    changed = true;
                }
                if *old == TabMark::Done {
                    info.time.viewed = info.time.idle;
                    changed = true;
                }
                if changed {
                    data.remember(info);
                }
            }
        }
        for (id, mark) in &marks {
            let status = if matches!(mark, TabMark::Running | TabMark::Waiting) {
                SessionStatus::Running
            } else {
                SessionStatus::Idle
            };
            if data.read(|s| s.status(id) != status) {
                data.set_status(&id.clone().into(), status);
            }
            if let Some(mut info) = data.read(|s| s.session(id).cloned()) {
                let original = info.clone();
                if let Some(title) = self.decorated.remove(id)
                    && info.title == Some(format!("? {title}"))
                {
                    info.title = Some(title);
                }
                if matches!(mark, TabMark::Unknown | TabMark::Elsewhere)
                    && let Some(title) = info.title.take()
                {
                    info.title = Some(format!("? {title}"));
                    self.decorated.insert(id.clone(), title);
                }
                if *mark == TabMark::Done {
                    info.time.idle = Some(info.time.viewed.unwrap_or_default() + 1.0);
                    info.outcome = None;
                } else if info.time.idle.is_some() {
                    info.time.viewed = info.time.idle;
                }
                if info != original {
                    data.remember(info);
                }
            }
            if *mark == TabMark::Waiting
                && !data.read(|state| {
                    state
                        .forms(id, None)
                        .iter()
                        .any(|form| form.info.id.0 == marker(id))
                })
            {
                attention(data, id, true);
            }
        }
        self.painted = marks;
    }
}
fn marker(id: &str) -> String {
    format!("switchboard-background-{id}")
}
// This display-only form has no answer fields. Remove it before focusing the session.
fn attention(data: &Data, id: &str, show: bool) {
    let (kind, body) = if show {
        (
            "form.created",
            json!({"form":{"id":marker(id),"sessionID":id,"title":"Needs you","fields":[]}}),
        )
    } else {
        ("form.cancelled", json!({"id":marker(id),"sessionID":id}))
    };
    if let Ok(event) = serde_json::from_value::<V2Event>(
        json!({"id":marker(id),"type":kind,"created":0,"location":{"directory":crate::UNREPORTED_FOLDER},"data":body}),
    ) {
        data.apply([event]);
    }
}
