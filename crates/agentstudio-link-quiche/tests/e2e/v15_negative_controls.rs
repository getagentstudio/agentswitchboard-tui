//! V15 and pq-cryptography V3's refusals, each driven to the gate it
//! names: a raw peer that proved nothing but its handshake sends what an
//! honest gateway never would (reads and command calls before any ticket, a
//! command call outside the ticket's grant, a ticket one byte
//! over 16 KiB, a ticket on a page stream before or after the connection's
//! ticket was accepted), the gateway carries an altered ticket, and a wrong
//! build that trusts the gateway's claim lets a read reach the Router.

use agentstudio_link_quiche::{GatewayCommand, GatewayOutput, NegativeControls};
use agentstudio_link_wire::wire_limits::MAX_WORKSPACE_TICKET_BYTES;
use agentstudio_link_wire::{
    CommandArguments, CommandCall, CommandCallKind, CommandRefusalReason, CommandReply,
    CommandWireOutcome, EventNumber, FollowRequest, FollowStart, FramingError, LinkMessage,
    PageEnd, RequestId, RouterReply, StreamKind, StreamRefusal, TicketRefusalReason,
    WorkspaceTicketBytes,
};

use crate::raw_link_client::{
    CONTROL_STREAM, FOLLOW_STREAM, PAGE_STREAM, RAW_CONNECTION, RawPhase, RawWrite,
    SECOND_PAGE_STREAM, control_hello, follow_read, frame_bytes, page_read, present, raw_connect,
    stream_open,
};
use crate::v15_harness::workspace;
use crate::v15_scene::{Scene, newest_page, router, screen, session};

fn refused_ticket_required(message: &LinkMessage) -> bool {
    *message == LinkMessage::StreamRefused(StreamRefusal::TicketRequired)
}

fn pin_of(scene: &Scene) -> agentstudio_link_core::PeerIdentity {
    scene
        .gateway
        .directory
        .dial_target(scene.central.machine, scene.clock_now())
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_page_and_follow_streams_before_any_ticket_are_refused_and_never_replayed() {
    let scene = Scene::start(router(), NegativeControls::none()).await;
    let ticket = scene.ticket(&[workspace(0)]);

    let mut replies = raw_connect(
        &pin_of(&scene),
        vec![
            RawPhase {
                after: None,
                writes: vec![control_hello()],
            },
            // The hello is accepted; no ticket has been presented.
            RawPhase {
                after: Some((CONTROL_STREAM, 1)),
                writes: vec![page_read(PAGE_STREAM, 1)],
            },
            // The page was refused; still no ticket, a follow.
            RawPhase {
                after: Some((PAGE_STREAM, 1)),
                writes: vec![follow_read()],
            },
            // Both refusals arrived; only now a valid ticket.
            RawPhase {
                after: Some((FOLLOW_STREAM, 1)),
                writes: vec![present(ticket)],
            },
            // Accepted: a new read, the positive control.
            RawPhase {
                after: Some((CONTROL_STREAM, 2)),
                writes: vec![page_read(SECOND_PAGE_STREAM, 2)],
            },
        ],
    )
    .await;
    replies
        .wait_for(SECOND_PAGE_STREAM, |message| {
            matches!(message, LinkMessage::PageEnd(_))
        })
        .await;

    assert_eq!(
        replies.frames(PAGE_STREAM),
        vec![LinkMessage::StreamRefused(StreamRefusal::TicketRequired)]
    );
    assert!(
        replies
            .frames(FOLLOW_STREAM)
            .iter()
            .any(refused_ticket_required)
    );
    assert!(matches!(
        replies.frames(CONTROL_STREAM).last(),
        Some(LinkMessage::WorkspaceTicketAccepted {
            grant_generation: 1
        })
    ));
    assert!(matches!(
        replies.frames(SECOND_PAGE_STREAM).last(),
        Some(LinkMessage::PageEnd(PageEnd::Whole { .. }))
    ));
    // Only the read asked after the ticket reached the Router: the two
    // refused ones were never queued or replayed.
    let router = scene.daemon.router.lock().unwrap();
    assert_eq!((router.attempted_reads, router.admitted_reads), (1, 1));
    assert_eq!(router.follow_reads, 0);
    assert_eq!(scene.daemon.handle.stats().streams_refused_by_ticket, 2);
}

/// Command streams the raw client opens after the page and follow streams.
const COMMAND_BEFORE_TICKET_STREAM: u64 = 16;
const COMMAND_OUTSIDE_GRANT_STREAM: u64 = 20;
const COMMAND_ADMITTED_STREAM: u64 = 24;

/// A command stream opened on `stream` carrying one prompt call for `session_name`.
fn command_call(stream: u64, request: u64, session_name: &str) -> RawWrite {
    RawWrite {
        stream,
        bytes: [
            stream_open(StreamKind::Command),
            frame_bytes(LinkMessage::CommandCall(CommandCall {
                request_id: RequestId(request),
                session: session(session_name),
                kind: CommandCallKind::Submit,
                arguments: CommandArguments::new(b"{\"prompt\":1}".to_vec()).unwrap(),
            })),
        ]
        .concat(),
        fin: true,
    }
}

/// M4 (gw/DEL-05): a command stream before any ticket is refused at once and never queued; once
/// a ticket is accepted, a call for a session outside its grant is refused at the daemon's
/// admission, and only a call inside the grant reaches the Router.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_a_command_before_any_ticket_or_outside_the_grant_never_reaches_the_router() {
    let scene = Scene::start(
        router().with_session("s-other", workspace(1)),
        NegativeControls::none(),
    )
    .await;
    let ticket = scene.ticket(&[workspace(0)]);

    let mut replies = raw_connect(
        &pin_of(&scene),
        vec![
            RawPhase {
                after: None,
                writes: vec![control_hello()],
            },
            // The hello is accepted; no ticket has been presented.
            RawPhase {
                after: Some((CONTROL_STREAM, 1)),
                writes: vec![command_call(COMMAND_BEFORE_TICKET_STREAM, 1, "s-granted")],
            },
            // Refused; only now a ticket for workspace 0.
            RawPhase {
                after: Some((COMMAND_BEFORE_TICKET_STREAM, 1)),
                writes: vec![present(ticket)],
            },
            // Accepted: one call outside the grant, one inside it.
            RawPhase {
                after: Some((CONTROL_STREAM, 2)),
                writes: vec![
                    command_call(COMMAND_OUTSIDE_GRANT_STREAM, 2, "s-other"),
                    command_call(COMMAND_ADMITTED_STREAM, 3, "s-granted"),
                ],
            },
        ],
    )
    .await;
    for stream in [COMMAND_OUTSIDE_GRANT_STREAM, COMMAND_ADMITTED_STREAM] {
        replies
            .wait_for(stream, |message| {
                matches!(message, LinkMessage::CommandReply(_))
            })
            .await;
    }

    assert_eq!(
        replies.frames(COMMAND_BEFORE_TICKET_STREAM),
        vec![LinkMessage::StreamRefused(StreamRefusal::TicketRequired)]
    );
    assert_eq!(
        replies.frames(COMMAND_OUTSIDE_GRANT_STREAM),
        vec![LinkMessage::CommandReply(CommandReply {
            request_id: RequestId(2),
            outcome: CommandWireOutcome::Refused(CommandRefusalReason::NotAdmitted),
        })]
    );
    assert_eq!(
        replies.frames(COMMAND_ADMITTED_STREAM),
        vec![LinkMessage::CommandReply(CommandReply {
            request_id: RequestId(3),
            outcome: CommandWireOutcome::Answered(
                RouterReply::new(b"{\"kind\":\"answered\"}".to_vec()).unwrap()
            ),
        })]
    );
    // Only the call inside the grant reached the Router.
    assert_eq!(
        scene.daemon.router.lock().unwrap().command_calls,
        vec!["s-granted".to_owned()]
    );
    let stats = scene.daemon.handle.stats();
    assert_eq!(stats.streams_refused_by_ticket, 1);
    assert_eq!(stats.commands_refused_at_admission, 1);
    assert_eq!(stats.command_calls_taken, 2);
}

/// A `PresentWorkspaceTicket` frame carrying `len` bytes, built by hand:
/// the ticket carrier refuses to hold more than 16 KiB.
fn oversized_ticket_frame(len: usize) -> Vec<u8> {
    let envelope: Vec<u8> = [
        13_u16.to_be_bytes().as_slice(),
        1_u16.to_be_bytes().as_slice(),
        RAW_CONNECTION.0.to_be_bytes().as_slice(),
        &[13],
    ]
    .concat();
    let body_len = u32::try_from(envelope.len() + len).unwrap();
    [
        body_len.to_be_bytes().as_slice(),
        &envelope,
        &vec![b'A'; len],
    ]
    .concat()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_a_ticket_one_byte_over_16_kib_is_refused_at_the_frame_boundary() {
    let scene = Scene::start(router(), NegativeControls::none()).await;

    let _replies = raw_connect(
        &pin_of(&scene),
        vec![
            RawPhase {
                after: None,
                writes: vec![control_hello()],
            },
            RawPhase {
                after: Some((CONTROL_STREAM, 1)),
                writes: vec![RawWrite {
                    stream: CONTROL_STREAM,
                    bytes: oversized_ticket_frame(MAX_WORKSPACE_TICKET_BYTES + 1),
                    fin: false,
                }],
            },
        ],
    )
    .await;
    let daemon = scene.daemon.handle.clone();
    scene
        .gateway
        .wait_until("the daemon refused the control stream's framing", || {
            daemon.stats().frames_refused > 0
        })
        .await;

    let stats = scene.daemon.handle.stats();
    assert_eq!(
        stats.last_frame_refusal,
        Some(FramingError::OversizedWorkspaceTicket {
            len: MAX_WORKSPACE_TICKET_BYTES + 1
        })
    );
    // No ticket verdict at all: the verifier never ran.
    assert_eq!(stats.tickets_accepted + stats.tickets_refused, 0);
    assert_eq!(scene.daemon.attempted_reads(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_a_ticket_on_a_page_stream_is_never_verified_or_installed() {
    let scene = Scene::start(router(), NegativeControls::none()).await;
    let ticket = scene.ticket(&[workspace(0)]);

    let mut replies = raw_connect(
        &pin_of(&scene),
        vec![
            RawPhase {
                after: None,
                writes: vec![control_hello()],
            },
            RawPhase {
                after: Some((CONTROL_STREAM, 1)),
                writes: vec![RawWrite {
                    stream: PAGE_STREAM,
                    bytes: [
                        stream_open(StreamKind::Page),
                        frame_bytes(LinkMessage::PresentWorkspaceTicket(ticket.clone())),
                    ]
                    .concat(),
                    fin: true,
                }],
            },
            // The same ticket on the control stream: the positive control.
            RawPhase {
                after: Some((PAGE_STREAM, 1)),
                writes: vec![present(ticket)],
            },
        ],
    )
    .await;
    replies
        .wait_for(CONTROL_STREAM, |message| {
            matches!(message, LinkMessage::WorkspaceTicketAccepted { .. })
        })
        .await;

    assert_eq!(
        replies.frames(PAGE_STREAM),
        vec![LinkMessage::StreamRefused(StreamRefusal::TicketRequired)]
    );
    // One verdict only: the control stream's.
    let stats = scene.daemon.handle.stats();
    assert_eq!((stats.tickets_accepted, stats.tickets_refused), (1, 0));
}

/// A data stream opened after the connection's ticket was accepted,
/// carrying `ticket` ahead of its `read`, in stream order.
fn ticket_then_read(
    stream: u64,
    kind: StreamKind,
    ticket: WorkspaceTicketBytes,
    read: LinkMessage,
) -> RawWrite {
    RawWrite {
        stream,
        bytes: [
            stream_open(kind),
            frame_bytes(LinkMessage::PresentWorkspaceTicket(ticket)),
            frame_bytes(read),
        ]
        .concat(),
        fin: true,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_a_ticket_on_an_admitted_page_or_follow_stream_is_never_verified_or_installed() {
    let scene = Scene::start(router(), NegativeControls::none()).await;
    let ticket = scene.ticket(&[workspace(0)]);
    // Wider than the grant: installed, it would be grant 2.
    let wider = scene.ticket(&[workspace(0), workspace(1)]);
    let refresh = scene.ticket(&[workspace(0)]);
    let follow = LinkMessage::FollowRequest(FollowRequest {
        session: session("s-granted"),
        start: FollowStart::After {
            position: EventNumber(0),
        },
        focus: screen("s-granted"),
    });

    let mut replies = raw_connect(
        &pin_of(&scene),
        vec![
            RawPhase {
                after: None,
                writes: vec![control_hello()],
            },
            RawPhase {
                after: Some((CONTROL_STREAM, 1)),
                writes: vec![present(ticket)],
            },
            // Admitted (grant 1): each new data stream carries the wider
            // ticket ahead of its read.
            RawPhase {
                after: Some((CONTROL_STREAM, 2)),
                writes: vec![
                    ticket_then_read(
                        PAGE_STREAM,
                        StreamKind::Page,
                        wider.clone(),
                        LinkMessage::PageRequest(newest_page(1, "s-granted")),
                    ),
                    ticket_then_read(FOLLOW_STREAM, StreamKind::LiveFollow, wider, follow),
                ],
            },
            // The follow's first event, sent only once both streams' reads
            // were served: a refresh on the control stream, the positive
            // control.
            RawPhase {
                after: Some((FOLLOW_STREAM, 1)),
                writes: vec![present(refresh)],
            },
        ],
    )
    .await;
    replies
        .wait_for(PAGE_STREAM, |message| {
            matches!(message, LinkMessage::PageEnd(_))
        })
        .await;
    let router = scene.daemon.router.clone();
    scene
        .gateway
        .wait_until("the follow's read reached the Router", || {
            router.lock().unwrap().follow_reads > 0
        })
        .await;
    scene.daemon.live("s-granted", 1, 8);
    replies
        .wait_for(CONTROL_STREAM, |message| {
            matches!(message, LinkMessage::WorkspaceTicketAccepted { grant_generation } if *grant_generation > 1)
        })
        .await;

    // The control stream's two tickets are the only ones verified: the
    // refresh is grant 2, so neither data stream's ticket was installed.
    assert_eq!(
        replies.frames(CONTROL_STREAM),
        vec![
            LinkMessage::HelloAccepted,
            LinkMessage::WorkspaceTicketAccepted {
                grant_generation: 1
            },
            LinkMessage::WorkspaceTicketAccepted {
                grant_generation: 2
            },
        ]
    );
    let stats = scene.daemon.handle.stats();
    assert_eq!((stats.tickets_accepted, stats.tickets_refused), (2, 0));
    // Neither data stream answered the ticket; each served its own read.
    let page = replies.frames(PAGE_STREAM);
    assert!(
        page.iter()
            .all(|message| matches!(message, LinkMessage::PageItem(_) | LinkMessage::PageEnd(_)))
    );
    assert!(matches!(
        page.last(),
        Some(LinkMessage::PageEnd(PageEnd::Whole { .. }))
    ));
    assert!(
        replies
            .frames(FOLLOW_STREAM)
            .iter()
            .all(|message| matches!(message, LinkMessage::FollowEvent(_)))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_an_altered_ticket_fails_its_ml_dsa_65_signature_and_no_read_is_asked() {
    let mut scene = Scene::start(router(), NegativeControls::none()).await;
    let ticket = scene.ticket(&[workspace(0)]);
    let mut altered = ticket.as_bytes().to_vec();
    // One character inside the signature, still canonical base64url.
    let at = altered.len() - 100;
    altered[at] = if altered[at] == b'A' { b'B' } else { b'A' };
    scene
        .gateway
        .handle
        .send(GatewayCommand::RequestPage(newest_page(1, "s-granted")));

    scene
        .gateway
        .dial(&scene.central, WorkspaceTicketBytes::new(altered).unwrap())
        .await
        .unwrap();
    let refused = scene
        .gateway
        .expect("the ticket's verdict", |output| match output {
            GatewayOutput::WorkspaceTicketRefused { reason, .. } => Some(*reason),
            _ => None,
        })
        .await;
    // Measured before the genuine ticket: the refused one let no read out.
    assert_eq!(
        scene.daemon.attempted_reads(),
        0,
        "no read reached the Router under the altered ticket"
    );
    // The genuine ticket on the same route: the positive control.
    scene
        .gateway
        .handle
        .send(GatewayCommand::RefreshWorkspaceTicket(ticket));
    let accepted = scene.gateway.ticket_accepted().await;
    let end = scene.gateway.page_end(2, "s-granted").await;

    assert_eq!(refused, TicketRefusalReason::InvalidSignature);
    assert_eq!(accepted, 1);
    assert!(matches!(end, PageEnd::Whole { .. }));
    let stats = scene.daemon.handle.stats();
    assert_eq!(
        stats.streams_refused_by_ticket, 0,
        "the held page never left early"
    );
    assert_eq!(stats.tickets_refused, 1);
}

/// The wrong build trusts whatever the gateway claims: the read the
/// product build refuses before any ticket (the first case here) reaches
/// the Router, which V15's oracle forbids.
#[cfg(feature = "test-support")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v15_wrong_build_trusting_the_gateways_claim_fails_the_oracle() {
    let wrong = NegativeControls {
        trust_gateway_claimed_identity: true,
        ..NegativeControls::none()
    };
    let scene = Scene::start(router(), wrong).await;

    let mut replies = raw_connect(
        &pin_of(&scene),
        vec![
            RawPhase {
                after: None,
                writes: vec![control_hello()],
            },
            RawPhase {
                after: Some((CONTROL_STREAM, 1)),
                writes: vec![page_read(PAGE_STREAM, 1)],
            },
        ],
    )
    .await;
    replies
        .wait_for(PAGE_STREAM, |message| {
            matches!(message, LinkMessage::PageEnd(_))
        })
        .await;

    // V15's oracle is "no read reaches the Router without a valid ticket";
    // the wrong build breaks it. The Router's own check still refuses.
    let router = scene.daemon.router.lock().unwrap();
    assert_eq!(router.attempted_reads, 1);
    assert_eq!(router.admitted_reads, 0);
    assert_eq!(scene.daemon.handle.stats().tickets_accepted, 0);
}
