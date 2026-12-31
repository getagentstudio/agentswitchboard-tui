use super::WaitingNotices;
use crate::{ActiveSession, fixture::active};
use agentstudio_gateway_contract::local_approval_wire::GatewayWaitingApproval as Offer;
use agstui_driving_core::{ApprovalListState, ApprovalSlot};
use opencode_plugin_abi::{
    Action, Attention, Dialog, Fetch, Host, Read, RequestId, Rgba, Route, SoundName, ThemeMode,
    Toast, When,
};
use serde_json::json;
use std::cell::RefCell;

#[derive(Default)]
struct Notified(RefCell<Vec<Attention>>);

impl Read for Notified {
    fn theme_mode(&self) -> ThemeMode {
        ThemeMode::Dark
    }
    fn color(&self, _: &str) -> Option<Rgba> {
        None
    }
}

impl Host for Notified {
    fn storage_set(&self, _: &str, _: serde_json::Value) {
        panic!("unexpected storage")
    }
    fn dispatch(&self, _: &str, _: Option<&str>) {
        panic!("unexpected command")
    }
    fn toast(&self, _: Toast) {
        panic!("unexpected toast")
    }
    fn attention(&self, attention: Attention) {
        self.0.borrow_mut().push(attention);
    }
    fn open_route(&self, _: &str) {
        panic!("unexpected route")
    }
    fn navigate(&self, _: Route) {
        panic!("unexpected navigation")
    }
    fn try_fetch(&self, _: Fetch) -> Result<RequestId, String> {
        Err("unexpected fetch".into())
    }
    fn dialog(&self, _: Dialog) {
        panic!("a waiting approval never opens a dialog by itself")
    }
    fn copy(&self, _: &str, _: Option<Action>) {
        panic!("unexpected copy")
    }
}

fn session(id: &str, waiting: &[&str]) -> ActiveSession {
    let mut session = active();
    session.target.session_id = id.into();
    let mut items = waiting
        .iter()
        .map(|id| {
            serde_json::from_value(json!({"kind":"providerApproval","requestId":id,
                "title":"SECRET-TITLE","subject":"SECRET-SUBJECT","options":[]}))
            .unwrap()
        })
        .collect::<Vec<Offer>>();
    items.push(
        serde_json::from_value(
            json!({"kind":"providerQuestion","requestId":"q","prompt":"?","fields":[]}),
        )
        .unwrap(),
    );
    session.approvals = Some(ApprovalSlot {
        latest_generation: 1,
        state: ApprovalListState::Ready {
            generation: 1,
            items: items.into(),
        },
        terminally_decided: Default::default(),
    });
    session
}

#[test]
fn each_approval_is_announced_once_and_a_question_is_left_to_opencode() {
    let host = Notified::default();
    let mut notices = WaitingNotices::default();
    let mut fenced = session("one", &["a"]);
    fenced.transcript_ready = false;
    let mut refreshing = session("one", &["a", "b", "c"]);
    refreshing.approvals.as_mut().unwrap().latest_generation = 2;
    for (step, total) in [
        (None, 0),
        (Some(session("one", &[])), 0),
        (Some(fenced), 0),
        (Some(session("one", &["a"])), 1),
        (Some(session("one", &["a"])), 1),
        (Some(refreshing), 1),
        (Some(session("one", &["a", "b"])), 2),
        // The same request number in another session is another request.
        (Some(session("two", &["a"])), 3),
        (Some(session("one", &["b"])), 3),
        (Some(session("two", &["a"])), 3),
        // It left the list and came back, so it waits anew.
        (Some(session("one", &["a", "b"])), 4),
    ] {
        notices.announce(&host, step.as_ref());
        assert_eq!(host.0.borrow().len(), total);
    }
    for notice in host.0.borrow().iter() {
        assert_eq!(notice.message, "Permission needs input");
        assert_eq!(notice.title, None);
        assert_eq!(notice.notify, Some(When::Blurred));
        assert_eq!(notice.sound.as_ref().unwrap().name, SoundName::Permission);
    }
}

#[test]
fn new_and_unshown_requests_each_notify_once_without_content() {
    let host = Notified::default();
    let mut notices = WaitingNotices::default();
    let mut screen = session("one", &[]);
    for (index,item) in [
        json!({"kind":"providerToolRequest","requestId":"new","title":"private","toolKind":"other",
            "input":{"kind":"notReported"},"changes":[],"texts":[],"locations":[],"attachments":[],"options":[]}),
        json!({"kind":"notShown","requestId":"unknown"})
    ].into_iter().enumerate() {
        let ApprovalListState::Ready {items,..} = &mut screen.approvals.as_mut().unwrap().state else {panic!("no list")};
        std::sync::Arc::make_mut(items).push(serde_json::from_value(item).unwrap());
        notices.announce(&host,Some(&screen));
        notices.announce(&host,Some(&screen));
        assert_eq!(host.0.borrow().len(),index+1);
        assert_eq!(host.0.borrow()[index].message,"Permission needs input");
    }
}

#[test]
fn unreadable_list_never_triggers_desktop_attention() {
    let host = Notified::default();
    let mut screen = session("one", &["a"]);
    screen.approvals.as_mut().unwrap().state = ApprovalListState::Unavailable {
        approvals_unreadable_since_ms: None,
        generation: 1,
        reason: "timeout".into(),
    };
    WaitingNotices::default().announce(&host, Some(&screen));
    assert!(host.0.borrow().is_empty());
}
