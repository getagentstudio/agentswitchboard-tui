use super::*;
use crate::{
    ScreenSnapshot,
    fixture::{Fixture, active},
};
use opencode_plugin_abi::Registered;

#[test]
fn turn_change_focus_loss_and_timeout_cannot_stop_a_new_turn() {
    let mut session = active();
    session.running_turn_id = Some("T1".into());
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(session),
        ..Default::default()
    });
    let state = fixture.handle.state();
    let tap = |now| {
        press(
            Registered::new("host", None).setup().host(),
            state,
            "ses_test",
            now,
        )
    };
    assert_eq!(tap(1), Handled::Consume);
    fixture
        .screen
        .lock()
        .unwrap()
        .active
        .as_mut()
        .unwrap()
        .running_turn_id = Some("T2".into());
    assert_eq!(tap(2), Handled::Consume);
    assert!(fixture.actions.try_recv().is_err());
    tap(3);
    assert!(state.reset_interrupt());
    tap(4);
    tap(WINDOW_MS + 4);
    assert!(fixture.actions.try_recv().is_err());
    tap(WINDOW_MS + 5);
    assert!(
        matches!(fixture.actions.try_recv(),Ok(PluginAction::Interrupt{turn_id,..}) if turn_id=="T2")
    );
    tap(WINDOW_MS + 6);
    tap(WINDOW_MS + 7);
    assert!(fixture.actions.try_recv().is_err());
}

#[test]
fn stop_requires_a_visible_choice_and_fresh_turn() {
    let mut session = active();
    session.running_turn_id = Some("one".into());
    let f = Fixture::new(ScreenSnapshot {
        active: Some(session),
        ..Default::default()
    });
    let name = "switchboard.confirm_stop";
    assert_eq!(f.command("switchboard.interrupt"), Handled::Consume);
    assert!(
        f.actions.try_recv().is_err(),
        "Stop ran before the box was painted"
    );
    f.view_now(name, (48, 12));
    f.key(name, "down");
    f.key(name, "enter");
    assert!(f.actions.try_recv().is_err());
    f.view(name, (48, 12));
    for c in ' '..='~' {
        f.event(name, serde_json::json!({"type":"key","key":c,"text":c}));
        assert!(f.actions.try_recv().is_err());
    }
    f.event(
        name,
        serde_json::json!({"type":"paste","text":"please make it quick"}),
    );
    f.key(name, "enter");
    assert!(f.actions.try_recv().is_err());
    f.command("switchboard.interrupt");
    f.view(name, (48, 12));
    f.key(name, "down");
    f.screen
        .lock()
        .unwrap()
        .active
        .as_mut()
        .unwrap()
        .running_turn_id = Some("two".into());
    f.key(name, "enter");
    assert!(f.actions.try_recv().is_err());
}
