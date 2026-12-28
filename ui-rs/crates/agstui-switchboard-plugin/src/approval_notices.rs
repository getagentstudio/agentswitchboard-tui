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
        let Some(session) = active.filter(|session| !session.approvals_paused()) else {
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
            .filter(|item| {
                matches!(
                    item,
                    Offer::ProviderApproval { .. }
                        | Offer::ProviderToolRequest { .. }
                        | Offer::NotShown { .. }
                )
            })
            .map(|item| DecisionKey {
                target: session.target.clone(),
                request_id: item.request_id().into(),
            })
            .collect::<BTreeSet<_>>();
        let new = waiting.difference(&self.announced).next().is_some();
        self.announced.retain(|key| key.target != session.target);
        self.announced.extend(waiting);
        if new {
            let mut notice = Attention::new("Permission needs input")
                .notify(When::Blurred)
                .sound(Sound::new(SoundName::Permission, When::Always));
            notice.title = host
                .session(&session.target.session_id)
                .and_then(|session| session.info.title);
            host.attention(notice);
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
