use crate::{ProjectionLimits, SessionProjection};
use agentstudio_gateway_contract::{
    observation_records::{
        Cursor, GapReason, OrderedRecord, RawRouterItem, SessionObservation, TranscriptEvent,
    },
    session_contract::{EndpointRef, SessionRef},
    session_read_wire::{
        AssembledPage, DecimalPosition, MessageGroup, PageEdge, ReadPageReply, SearchHitRef,
        SessionPosition,
    },
};
use serde_json::{Value, json};

pub fn target() -> SessionRef {
    SessionRef {
        endpoint: EndpointRef {
            service_id: "11111111-2222-3333-4444-555555555555".into(),
            endpoint_id: "codex-local".into(),
        },
        session_id: "example".into(),
    }
}
pub fn hit(order: u64) -> SearchHitRef {
    SearchHitRef {
        history_id: "h".into(),
        item_id: format!("i{order}"),
        place: DecimalPosition(order),
        revision: DecimalPosition(order),
    }
}
pub fn raw(value: Value) -> RawRouterItem {
    serde_json::from_str(&value.to_string()).unwrap()
}
pub fn item(order: u64, body: Value) -> RawRouterItem {
    raw(json!({"id":format!("i{order}"),"order":order.to_string(),"firstSeenAtMs":42,"body":body}))
}
pub fn bounded(text: &str) -> Value {
    json!({"cut":false,"text":text})
}
pub fn user(order: u64, text: &str) -> RawRouterItem {
    item(
        order,
        json!({"kind":"user","body":{"kind":"message","sender":"reader","text":bounded(text)}}),
    )
}
pub fn assistant(order: u64, group: u64, body: Value) -> RawRouterItem {
    item(
        order,
        json!({"kind":"assistant","group":{"id":format!("g{group}"),"order":group.to_string()},"body":body}),
    )
}
pub fn tool(order: u64, group: u64, text: &str) -> RawRouterItem {
    assistant(
        order,
        group,
        json!({"kind":"toolCall","call":{
            "kind":"execute","title":bounded(text),"sourceName":bounded(text),
            "action":{"kind":"shell","command":bounded(text),"folder":bounded(text)},
            "state":{"kind":"failed","output":bounded(text),"message":bounded(text),"exitCode":7},
            "locations":[{"path":bounded(text),"line":3}],"omittedLocations":"5"
        }}),
    )
}
pub fn session(order: u64, body: Value) -> RawRouterItem {
    item(order, json!({"kind":"session","body":body}))
}
pub fn usage(order: u64) -> RawRouterItem {
    session(
        order,
        json!({"kind":"usage","reading":{"metric":{"kind":"inputTokens"},"amount":{"kind":"count","value":"420"},"scope":"turn"}}),
    )
}
pub fn single(item: RawRouterItem) -> MessageGroup {
    MessageGroup { items: vec![item] }
}
pub fn page(first: u64, messages: Vec<MessageGroup>) -> AssembledPage {
    AssembledPage {
        pin_id: "pin".into(),
        as_of: SessionPosition::SavedHistory {
            history_id: "h".into(),
            event: DecimalPosition(10000),
        },
        messages,
        older: if first > 1 {
            PageEdge::More {
                from: DecimalPosition(first),
            }
        } else {
            PageEdge::Exhausted
        },
        newer: PageEdge::Exhausted,
        hit: None,
        hit_depth: None,
    }
}
pub fn users(first: u64, last: u64) -> AssembledPage {
    page(
        first,
        (first..=last).map(|n| single(user(n, "hello"))).collect(),
    )
}
pub fn reply(page: AssembledPage) -> ReadPageReply {
    ReadPageReply::Ok {
        target: target(),
        page,
    }
}
pub fn loaded(limits: ProjectionLimits, page: AssembledPage) -> SessionProjection {
    let (mut projection, ticket, _) = SessionProjection::open(target(), 1, limits).unwrap();
    projection.publish(ticket, reply(page)).unwrap();
    projection
}
pub fn cursor() -> Cursor {
    Cursor {
        epoch: 3,
        sequence: 8,
    }
}
pub fn live(item: RawRouterItem) -> SessionObservation {
    SessionObservation::Live {
        cursor: cursor(),
        record: OrderedRecord {
            sequence: 8,
            event: TranscriptEvent::SessionItem { item },
        },
    }
}
pub fn gap() -> SessionObservation {
    SessionObservation::Gap {
        cursor: cursor(),
        reason: GapReason::Lag,
    }
}
pub fn piece(value: Value) -> SessionObservation {
    SessionObservation::LivePiece {
        frame: serde_json::from_str(&value.to_string()).unwrap(),
    }
}
pub fn open_text(id: &str, text: &str) -> SessionObservation {
    piece(
        json!({"kind":"openText","ordinal":1,"partRevision":2,"itemId":id,"partId":"p","text":bounded(text)}),
    )
}
pub fn addition(id: &str, revision: u32, from: u32, text: &str) -> SessionObservation {
    piece(
        json!({"kind":"textAddition","ordinal":2,"partRevision":revision,"itemId":id,"partId":"p","fromByte":from,"text":text}),
    )
}
