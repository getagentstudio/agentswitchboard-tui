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
    assert_eq!(
        registry.renders().next().unwrap().1.path,
        "session.composer.top"
    );
    assert!(
        registry
            .renders()
            .any(|(_, placement, _)| placement.path == "app")
    );
    let keys = registry.layers()[0]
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
                        assert!(!Arc::ptr_eq(&outer.0, &super::bound().unwrap().0))
                    });
                    assert!(Arc::ptr_eq(&outer.0, &super::bound().unwrap().0));
                });
                assert!(super::bound().is_err());
            });
        }
    });
}
