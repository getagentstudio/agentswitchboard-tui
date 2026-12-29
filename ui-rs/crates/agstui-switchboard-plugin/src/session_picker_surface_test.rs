use super::*;
use crate::fixture::Fixture;
use serde_json::json;

#[test]
fn activity_reordering_preserves_identity_but_replacement_refuses_the_click() {
    let row = |id: &str| {
        serde_json::from_value::<ListedSession>(
            json!({"machineId":"local","title":"same","sessionId":id}),
        )
        .unwrap()
    };
    let painted = row("second");
    let fixture = Fixture::new(ScreenSnapshot {
        sessions: SessionListViewState::Loaded {
            generation: 4,
            sessions: vec![row("first"), painted.clone()],
            partial: false,
            workspace_filter_applied: None,
        },
        ..Default::default()
    });
    assert_eq!(fixture.command(NAME), Handled::Consume);
    assert!(matches!(
        fixture.actions.try_recv(),
        Ok(PluginAction::ShowSessions)
    ));
    let replace = |rows| {
        if let SessionListViewState::Loaded { sessions, .. } =
            &mut fixture.screen.lock().unwrap().sessions
        {
            *sessions = rows;
        }
    };
    replace(vec![painted.clone(), row("first")]);
    assert!(fixture.handle.open_painted_session(4, &painted));
    assert!(matches!(fixture.actions.try_recv(),Ok(PluginAction::Focus(found)) if found==painted));
    replace(vec![row("first"), row("third")]);
    assert!(!fixture.handle.open_painted_session(4, &painted));
    assert!(fixture.actions.try_recv().is_err());
}

#[test]
fn retry_only_while_idle_or_failed() {
    let fixture = Fixture::new(ScreenSnapshot::default());
    fixture.handle.retry_sessions();
    assert!(matches!(
        fixture.actions.try_recv(),
        Ok(PluginAction::RefreshSessions)
    ));
    fixture.screen.lock().unwrap().sessions = SessionListViewState::Loading {
        generation: 1,
        started_at_ms: 0,
    };
    fixture.handle.retry_sessions();
    assert!(fixture.actions.try_recv().is_err());
    fixture.screen.lock().unwrap().sessions = SessionListViewState::Error {
        generation: 1,
        message: "offline".into(),
    };
    fixture.handle.retry_sessions();
    assert!(matches!(
        fixture.actions.try_recv(),
        Ok(PluginAction::RefreshSessions)
    ));
}
