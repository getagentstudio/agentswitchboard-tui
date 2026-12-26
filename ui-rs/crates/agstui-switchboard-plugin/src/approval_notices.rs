//! One desktop notification for each approval that starts to wait.
use crate::{ActiveSession, PluginHandle};
use agentstudio_gateway_contract::local_approval_wire::GatewayWaitingApproval as Offer;
use agstui_driving_core::{ApprovalSlot, DecisionKey};
use opencode_plugin_abi::{Attention, Host, Setup, Sound, SoundName, When};
use std::{cell::RefCell, collections::BTreeSet};

/// Sends one notification for each approval that starts to wait on the session on the screen, as
/// OpenCode does for the questions it shows as forms.
#[derive(Default)]
struct WaitingNotices {
    announced: BTreeSet<DecisionKey>,
}

impl WaitingNotices {
    fn announce(&mut self, host: &dyn Host, active: Option<&ActiveSession>) {
        let Some(session) = active.filter(|session| !session.approvals_fenced) else {
            return;
        };
        let Some(items) = session
            .approvals
            .as_ref()
            .and_then(ApprovalSlot::fresh_items)
        else {
            return;
        };
        let waiting = items
            .iter()
            .filter(|item| matches!(item, Offer::ProviderApproval { .. }))
            .map(|item| DecisionKey {
                target: session.target.clone(),
                request_id: item.request_id().into(),
            })
            .collect::<BTreeSet<_>>();
        let new = waiting.difference(&self.announced).next().is_some();
        self.announced.retain(|key| key.target != session.target);
        self.announced.extend(waiting);
        if new {
            host.attention(Attention {
                title: host
                    .session(&session.target.session_id)
                    .and_then(|session| session.info.title),
                message: "Permission needs input".into(),
                notify: Some(When::Blurred),
                sound: Some(Sound {
                    name: SoundName::Permission,
                    when: When::Always,
                    volume: None,
                }),
            });
        }
    }
}

pub fn register(setup: &mut Setup<'_>, handle: PluginHandle) {
    let notices = RefCell::new(WaitingNotices::default());
    setup.on_wake(move |host| {
        notices
            .borrow_mut()
            .announce(host, handle.state().snapshot().active.as_ref());
    });
}

#[cfg(test)]
#[path = "approval_notices_test.rs"]
mod tests;
