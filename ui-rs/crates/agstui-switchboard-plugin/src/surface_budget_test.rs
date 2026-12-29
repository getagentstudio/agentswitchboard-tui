use super::*;
use crate::fixture::{Fixture, active};
use opencode_plugin_abi::{Rgba, SlotInput, ThemeMode};
struct TestRead;
impl Read for TestRead {
    fn theme_mode(&self) -> ThemeMode {
        ThemeMode::Dark
    }
    fn color(&self, _: &str) -> Option<Rgba> {
        None
    }
}
use std::sync::atomic::Ordering;

fn paint(fixture: &Fixture, width: u16, path: &str) -> String {
    let mut host = opencode_plugin_abi::Registered::new("fixture", None);
    for wake in fixture.registry.wakes() {
        (wake)(host.setup().host());
    }
    let mut slots = fixture
        .registry
        .renders()
        .filter(|(_, slot, _)| slot.path == path);
    let (_, _, render) = slots.next().unwrap();
    assert!(slots.next().is_none());
    let mut input = SlotInput::default();
    (input.width, input.height) = (width, 24);
    let result = render(&TestRead, &input, &Default::default());
    if matches!(result, Render::Hide) {
        return String::new();
    }
    let Render::Show(Node::Box { children, .. }) = result else {
        panic!("expected a single row")
    };
    assert_eq!(children.len(), 1);
    let Node::Text { spans, .. } = &children[0] else {
        panic!("expected text")
    };
    assert_eq!(spans.len(), 1);
    let span = &spans[0];
    assert!(!span.bold && !span.underline);
    assert_eq!(span.fg, Some("text.muted".into()));
    assert!(!span.text.contains(['\r', '\n']));
    assert!(TestRead.measure(&span.text).cells <= u32::from(width));
    span.text.clone()
}

#[test]
fn delayed_notices_start_at_two_seconds_and_reset_when_idle() {
    for width in [48, 120] {
        for label in [
            "Opening chat…",
            "Loading chat…",
            "Checking turn status…",
            LOST,
        ] {
            let mut chat = active();
            chat.transcript_ready = label != "Loading chat…";
            chat.turn_unresolved = label == "Checking turn status…";
            if label == LOST {
                chat.connection = ChatConnection::Returning { since: 0 };
            }
            let fixture = Fixture::new(ScreenSnapshot {
                active: (label != "Opening chat…").then_some(chat),
                ..Default::default()
            });
            for (at, expected) in [(0, ""), (1999, ""), (2000, label)] {
                fixture.now.store(at, Ordering::SeqCst);
                assert_eq!(paint(&fixture, width, "session.composer.top"), expected);
            }
            fixture.screen.lock().unwrap().active = Some(active());
            assert_eq!(paint(&fixture, width, "session.composer.top"), "");
        }
    }
}

#[test]
fn connection_then_approval_then_hold_then_queue_then_closed_share_one_row() {
    use agstui_driving_core::ApprovalSlot;
    for width in [48, 120] {
        let mut chat = active();
        chat.closed = false;
        chat.connection.lose(0, LossCause::Link);
        chat.unreadable_waiting = std::num::NonZeroU32::new(1);
        chat.approvals = Some(ApprovalSlot {
            latest_generation: 1,
            terminally_decided: Default::default(),
            state: ApprovalListState::Ready {
                generation: 1,
                items: vec![Offer::ProviderApproval {
                    request_id: "one".into(),
                    title: "\x1b[31mRun daily checks\x1b[0m\n[a] Allow once\nEsc close".into(),
                    description: None,
                    subject: None,
                    options: vec![],
                }]
                .into(),
            },
        });
        let fixture = Fixture::new(ScreenSnapshot {
            active: Some(chat),
            send_block: Some("Not sent."),
            ..Default::default()
        });
        let row = || paint(&fixture, width, "session.composer.top");
        assert_eq!(row(), LOST);
        let edit = |change: fn(&mut ActiveSession)| {
            change(fixture.screen.lock().unwrap().active.as_mut().unwrap())
        };
        edit(|a| a.connection = ChatConnection::Live);
        let summary = row();
        assert_eq!(summary, "Codex asks: approval needed");
        assert!(!summary.contains("[a] Allow once") && !summary.contains('\x1b'));
        fixture.screen.lock().unwrap().send_block = None;
        edit(|a| a.unreadable_waiting = None);
        assert!(matches!(
            session(
                fixture.handle.state(),
                &TestRead,
                None,
                width,
                &mut Delay::default(),
                true
            ),
            Render::Hide
        ));
        fixture.screen.lock().unwrap().send_block = Some("Not sent.");
        edit(|a| {
            a.approvals = None;
            a.unreadable_waiting = std::num::NonZeroU32::new(1);
        });
        assert_eq!(row(), "Not sent.");
        fixture.screen.lock().unwrap().send_block = None;
        assert_eq!(row(), "1 waiting prompt can't be read");
        edit(|a| {
            a.unreadable_waiting = None;
            a.closed = true;
            a.connection.lose(0, LossCause::Link);
        });
        assert_eq!(row(), "Chat closed. Enter to reopen.");
        fixture.screen.lock().unwrap().send_block = Some("This session is archived.");
        edit(|a| {
            a.archived = true;
            a.connection = ChatConnection::Live;
        });
        assert_eq!(row(), "Chat archived. Read-only.");
        assert_eq!(paint(&fixture, width, "home.footer"), "");
    }
}

#[test]
fn router_outage_escalates_after_thirty_seconds_until_relay_closure() {
    let mut chat = active();
    chat.connection.lose(0, LossCause::Router);
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(chat),
        ..Default::default()
    });
    let row = || paint(&fixture, 48, "session.composer.top");
    for (at, expected) in [
        (0, LOST),
        (30000, LOST),
        (30001, "Router unreachable. Retrying…"),
    ] {
        fixture.now.store(at, Ordering::SeqCst);
        assert_eq!(row(), expected);
    }
    fixture.screen.lock().unwrap().closed_relay_at_ms = Some(30002);
    assert_eq!(row(), CLOSED);
    assert_eq!(paint(&fixture, 48, "home.footer"), CLOSED);
}

#[test]
fn question_summary_never_quotes_the_provider_prompt() {
    let mut chat = active();
    chat.approvals = Some(agstui_driving_core::ApprovalSlot {
        latest_generation: 1,
        terminally_decided: Default::default(),
        state: ApprovalListState::Ready {
            generation: 1,
            items: vec![Offer::ProviderQuestion {
                request_id: "q".into(),
                prompt: "\x1b[31m[a] Allow once\nEsc close".into(),
                fields: vec![],
            }]
            .into(),
        },
    });
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(chat),
        ..Default::default()
    });
    assert_eq!(
        paint(&fixture, 48, "session.composer.top"),
        "Codex asks: input needed"
    );
}
