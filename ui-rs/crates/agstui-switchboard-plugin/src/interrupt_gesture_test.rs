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
