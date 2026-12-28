use super::{PluginHandle, with_bound_state};
use crate::{PLUGIN_ID, ScreenSnapshot, SwitchboardPluginState, plugin};
use opencode_plugin_abi::Registered;
use std::sync::{Arc, Barrier};

fn register() -> Result<Registered, String> {
    let mut registry = Registered::new(PLUGIN_ID, None);
    (plugin().setup)(&mut registry.setup())?;
    Ok(registry)
}

#[test]
fn setup_requires_a_scoped_binding_and_registers_controls() {
    assert_eq!(
        register().err().as_deref(),
        Some("switchboard plugin state not bound")
    );
    let handle = PluginHandle::new(SwitchboardPluginState::new(ScreenSnapshot::default, |_| {}));
    let registry = with_bound_state(handle, register).unwrap();
    assert!(register().is_err());
    let commands = registry
        .commands()
        .map(|(c, _)| c.name.as_str())
        .collect::<Vec<_>>();
    for name in [
        "sessions",
        "approvals",
        "search",
        "interrupt",
        "restore_composer",
        "check_status",
        "jump_latest",
        "reconnect",
        "btw",
        "close",
        "archive",
    ] {
        assert!(
            commands.contains(&format!("switchboard.{name}").as_str()),
            "{name}"
        );
    }
    assert_eq!(registry.surfaces().len(), 5);
    assert!(
        registry
            .surfaces()
            .iter()
            .any(|s| s.name == "switchboard.confirm_stop")
    );
    assert_eq!(
        registry.renders().next().unwrap().1.path,
        "session.composer.top"
    );
    assert!(commands.contains(&"switchboard.waiting_prompts"));
    let keys = registry
        .layers()
        .iter()
        .find(|(layer, _)| layer.keys.iter().any(|b| b.key == "f8"))
        .unwrap()
        .0
        .keys
        .iter()
        .map(|b| b.key.as_str())
        .collect::<Vec<_>>();
    assert_eq!(keys, ["f6", "f7", "f8", "ctrl+f", "/"]);
}

#[test]
fn nested_and_parallel_scopes_restore_their_own_instance() {
    let barrier = Barrier::new(2);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                let make = || {
                    PluginHandle::new(SwitchboardPluginState::new(ScreenSnapshot::default, |_| {}))
                };
                let outer = make();
                with_bound_state(outer.clone(), || {
                    barrier.wait();
                    with_bound_state(make(), || {
                        assert!(!Arc::ptr_eq(&outer.state, &super::bound().unwrap().state))
                    });
                    assert!(Arc::ptr_eq(&outer.state, &super::bound().unwrap().state));
                });
                assert!(super::bound().is_err());
            });
        }
    });
}

#[test]
fn f8_uses_the_displayed_loss_before_the_command_palette_wakes() {
    use crate::{
        PluginAction,
        fixture::{Fixture, active},
    };
    use opencode_plugin_abi::interact::Handled;
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(active()),
        ..Default::default()
    });
    // The command was disabled at setup. A render can see loss before
    // the separate command-enable effect has reached the host.
    let key = serde_json::from_value(serde_json::json!({"type":"key","key":"f8"})).unwrap();
    let press = || {
        (fixture
            .registry
            .layers()
            .iter()
            .find(|(layer, _)| layer.keys.iter().any(|b| b.key == "f8"))
            .unwrap()
            .1)(Registered::new("host", None).setup().host(), &key)
    };
    assert_eq!(press(), Handled::Consume);
    assert!(fixture.actions.try_recv().is_err());
    let mut chat = active();
    chat.connection
        .lose(1, agstui_driving_core::LossCause::Link);
    fixture.screen.lock().unwrap().active = Some(chat.clone());
    assert_eq!(press(), Handled::Consume);
    assert!(
        matches!(fixture.actions.try_recv(),Ok(PluginAction::Reconnect(target)) if target==chat.target)
    );
    assert!(fixture.actions.try_recv().is_err());
    chat.connection
        .lose(2, agstui_driving_core::LossCause::Relay);
    fixture.screen.lock().unwrap().active = Some(chat);
    assert_eq!(press(), Handled::Consume);
    assert!(fixture.actions.try_recv().is_err());
}

#[test]
fn relay_loss_ends_the_wait_before_a_plugin_wake() {
    let fixture = crate::fixture::Fixture::new(ScreenSnapshot::default());
    let state = fixture.handle.state();
    let ticket = state.show_prompt_wait(None, "Mac".into());
    assert!(state.waiting_for_prompt(&ticket));
    fixture.screen.lock().unwrap().closed_relay_at_ms = Some(1);
    assert!(state.prompt_wait_line(None, 80).is_none());
    assert!(!state.waiting_for_prompt(&ticket));
}
