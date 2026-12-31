use super::budget_tests::{History, MACHINE, target};
use super::*;
use crate::approvals::{
    central_approval_source::CentralPersonLinkApprovalSource,
    session_approval_source::{ApprovalSourceError, SessionApprovalSource},
};
use crate::remote::person_link_session_list::tests::summary;
use agentstudio_gateway_contract::local_approval_wire::{
    GatewayWaitingApproval, TOO_MANY_REQUESTS,
};
use approval_request_protocol::{APPROVAL_OFFER_MAX_BYTES, ApprovalListReply, ApprovalRequestId};
use central_link_protocol::person_link_rpc::ListPersonApprovalsRpc;
use futures_util::FutureExt;
use serde_json::json;
use std::collections::VecDeque;

#[derive(Default)]
pub(super) struct Pages {
    pub(super) frames: VecDeque<String>,
    total: usize,
    pub(super) sent: usize,
    malformed: bool,
    unrelated_kind: bool,
    largest: bool,
}

fn id(page: usize) -> String {
    format!("01938a3e-7c2d-7a11-8b22-33445567{page:04x}")
}

impl Pages {
    pub(super) fn queue(
        &mut self,
        correlation_id: CorrelationId,
        target: fleet_identity_protocol::OrganizationId,
        cursor: Option<ApprovalRequestId>,
    ) {
        assert_eq!(
            cursor.map(|id| id.to_string()),
            (self.sent > 0).then(|| id(self.sent))
        );
        self.sent += 1;
        let mut offer = json!({
            "title":"Whole request","tool":"shell","kind":"execute","input":{"kind":"notReported"},
            "changes":[],"texts":[""],"locations":[],"attachments":[],
            "options":[{"id":255,"effect":"allow","label":"Once","lasts":{"kind":"thisRequest"}}]
        });
        if self.largest {
            let remaining = APPROVAL_OFFER_MAX_BYTES - offer.to_string().len();
            offer["texts"][0] = json!("x".repeat(remaining));
            assert_eq!(offer.to_string().len(), APPROVAL_OFFER_MAX_BYTES);
        }
        let body: ApprovalListReply = serde_json::from_value(json!({
            "kind":"page", "next":(self.sent < self.total).then(|| id(self.sent)),
            "items":[{
                "requestId":id(self.sent),"sessionId":summary(1,MACHINE,"seen").central_session_id,
                "kind":"providerToolRequest","offer":offer,
                "state":{"kind":"waiting","status":"pending"},
                "window":{"raisedAt":"2026-12-11T10:00:00Z","deadline":"2026-12-11T11:00:00Z"}
            }]
        }))
        .unwrap();
        let reply = ListPersonApprovalsRpc::reply(Envelope { target, body });
        let frame = encode_text(
            &LinkFrame::Data(DataFrame::CentralCallReply {
                correlation_id: correlation_id.clone(),
                result: Box::new(TypedCallResult::Answered { reply }),
            }),
            FrameDirection::ToRouter,
        )
        .unwrap();
        assert!(frame.len() <= 1024 * 1024);
        let unknown = frame.replace("providerToolRequest", "futureRequest");
        assert_ne!(frame, unknown);
        let ours = String::from(correlation_id);
        self.frames.push_back("bad JSON".into());
        self.frames.push_back(r#"{"kind":"unknown"}"#.into());
        self.frames.push_back(unknown.replace(&ours, &id(0)));
        if self.unrelated_kind {
            self.frames.push_back(
                json!({
                    "kind":"callMac", "correlationId":ours, "request":{"kind":"futureCall"}
                })
                .to_string(),
            );
        }
        self.frames
            .push_back(if self.malformed { unknown } else { frame });
    }
}

fn list(
    pages: Pages,
) -> (
    History,
    Result<Vec<GatewayWaitingApproval>, ApprovalSourceError>,
) {
    let history = History::with_approval_pages(pages);
    let source = CentralPersonLinkApprovalSource::new(
        history.client.clone(),
        MACHINE.parse().unwrap(),
        Default::default(),
    );
    let start = history.now();
    let result = source
        .list_waiting_approvals(&target("seen"))
        .now_or_never()
        .expect("an available reply needs no clock advance");
    assert_eq!(history.now(), start);
    (history, result)
}

#[tokio::test]
async fn unreadable_reply_keeps_the_socket_for_the_next_call_without_replaying() {
    let (history, result) = list(Pages {
        malformed: true,
        ..Default::default()
    });
    let Err(ApprovalSourceError::Unavailable { reason }) = result else {
        panic!("missing failure")
    };
    assert_eq!(reason, "Central's reply could not be read");
    history.assert_dials(1);
    let before_follow_up = history.now();
    let next = history
        .client
        .list_person_sessions(None)
        .now_or_never()
        .unwrap()
        .unwrap();
    assert_eq!(next.sessions, vec![summary(1, MACHINE, "seen")]);
    assert_eq!(history.now(), before_follow_up);
    history.assert_dials(1);
    assert_eq!(history.approval_pages_sent(), 1);
}

#[tokio::test]
async fn malformed_non_reply_with_our_id_does_not_end_the_call() {
    let (history, result) = list(Pages {
        unrelated_kind: true,
        ..Default::default()
    });
    let items = result.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].request_id(), id(1));
    history.assert_dials(1);
}

#[tokio::test]
async fn waiting_pages_are_complete_or_explicitly_unavailable() {
    for total in [9, 32, 33] {
        let (history, result) = list(Pages {
            total,
            ..Default::default()
        });
        assert_eq!(history.approval_pages_sent(), total.min(32));
        if total > 32 {
            let Err(ApprovalSourceError::Unavailable { reason }) = result else {
                panic!("partial list")
            };
            assert_eq!(reason, TOO_MANY_REQUESTS);
        } else {
            let items = result.unwrap();
            assert_eq!(
                items
                    .iter()
                    .map(GatewayWaitingApproval::request_id)
                    .collect::<Vec<_>>(),
                (1..=total).map(id).collect::<Vec<_>>()
            );
        }
    }
}

#[tokio::test]
async fn largest_offer_survives_a_full_page_and_unrelated_malformed_frames() {
    let (_, result) = list(Pages {
        largest: true,
        ..Default::default()
    });
    let items = result.unwrap();
    let [GatewayWaitingApproval::ProviderToolRequest { texts, options, .. }] = items.as_slice()
    else {
        panic!("missing tool")
    };
    assert_eq!(options[0].id, 255);
    assert!(texts[0].len() > APPROVAL_OFFER_MAX_BYTES - 512);
    assert!(texts[0].bytes().all(|byte| byte == b'x'));
}
