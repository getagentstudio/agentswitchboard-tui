use super::{Fixture, Handled, PluginAction, ScreenSnapshot, active};
#[test]
fn upload_and_ready_do_not_appear_together() {
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(active()),
        file_line: Some("Uploading …".into()),
        ..Default::default()
    });
    assert_eq!(
        crate::fixture::text(&fixture.view("switchboard.status", (48, 24))),
        "Uploading …"
    );
    fixture.screen.lock().unwrap().file_line = None;
    assert_eq!(
        crate::fixture::text(&fixture.view("switchboard.status", (48, 24))),
        ""
    );
}
#[test]
fn reload_only_jumps_from_a_trimmed_chat() {
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(active()),
        ..Default::default()
    });
    let press = || fixture.command("switchboard.jump_latest");
    assert_eq!(press(), Handled::Pass);
    fixture
        .screen
        .lock()
        .unwrap()
        .active
        .as_mut()
        .unwrap()
        .newer_trimmed = true;
    assert_eq!(press(), Handled::Consume);
    assert!(
        matches!(fixture.actions.try_recv(),Ok(PluginAction::JumpLatest(target)) if target==active().target)
    );
}
