use super::{Event, marker};
use agentstudio_gateway_contract::local_gateway_wire::RequestId;
#[test]
fn stderr_markers_retain_their_wire_spelling() {
    let id = || RequestId::Integer(7);
    let events = [
        Event::Dispatch {
            tool: "session_focus".into(),
            request: id(),
            detail: " switch=2".into(),
        },
        Event::ApprovalDecided {
            request: id(),
            outcome: "tooLate",
        },
        Event::ObservationOpen(id()),
        Event::ObservationClose(id()),
        Event::ObservationRefused {
            request: id(),
            reason: "order".into(),
        },
        Event::NoPeer,
        Event::Reconnected(3),
        Event::DialRefused("dial".into()),
        Event::TicketRefused("ticket".into()),
        Event::RefreshSent,
        Event::RefreshRefused("expired".into()),
        Event::ReloadRefused("the machine id changed".into()),
    ];
    assert_eq!(
        events.map(marker),
        [
            "gateway-dispatch tool=session_focus request=Integer(7) switch=2",
            "gateway-approval-decided request=Integer(7) outcome=tooLate",
            "gateway-observation-open request=Integer(7)",
            "gateway-observation-close request=Integer(7)",
            "gateway-observation-refused request=Integer(7) reason=order",
            "gateway-link-refused stage=peer-directory reason=no-peer",
            "gateway-link reconnected connection=3",
            "gateway-link reconnect-dial-refused reason=dial",
            "gateway-link reconnect-ticket-refused reason=ticket",
            "gateway-ticket-refresh-sent",
            "gateway-ticket-refresh-refused reason=expired",
            "gateway-reload-refused reason=the machine id changed"
        ]
    );
}
