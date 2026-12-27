use super::*;
use agentstudio_gateway_contract::{
    local_approval_wire::{GatewayWaitingApproval, TOO_MANY_REQUESTS},
    local_gateway_wire::{RESPONSE_BYTES, RequestId},
};
use serde_json::json;

#[test]
fn one_full_page_fits_and_an_overflow_returns_no_partial_list() {
    let offer: GatewayWaitingApproval = serde_json::from_value(json!({
        "kind":"providerToolRequest","requestId":"r","title":"Check","tool":null,
        "toolKind":"other","input":{"kind":"reported","json":"\\".repeat(520_192)},
        "changes":[],"locations":[],"texts":[],"attachments":[],"options":[]
    }))
    .unwrap();
    for count in [1, 2] {
        let list = SessionApprovalsReply::Ready {
            items: vec![offer.clone(); count],
        };
        let result = encode_waiting_list(RequestId::Integer(1), list.clone());
        let GatewayCallOutcome::UnaryJson { body } = result else {
            panic!("missing readable response")
        };
        assert!(body.len() <= RESPONSE_BYTES);
        let response: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let expected = if count == 1 {
            list
        } else {
            SessionApprovalsReply::Unavailable {
                reason: TOO_MANY_REQUESTS.into(),
            }
        };
        assert_eq!(response["result"]["structuredContent"], json!(expected));
        assert_eq!(
            response["result"]["content"][0]["text"],
            serde_json::to_string(&expected).unwrap()
        );
    }
}
