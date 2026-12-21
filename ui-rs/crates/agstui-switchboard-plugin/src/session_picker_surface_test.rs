use super::NAME;
use crate::{
    PluginAction, ScreenSnapshot,
    fixture::{Fixture, GRIDS, text},
};
use agentstudio_gateway_contract::session_list_wire::ListedSession;
use agstui_driving_core::SessionListViewState;

#[test]
fn loading_and_error_are_distinct_from_no_matches() {
    let fixture = Fixture::new(ScreenSnapshot {
        sessions: SessionListViewState::Loading {
            generation: 1,
            started_at_ms: 0,
        },
        ..Default::default()
    });
    assert!(text(&fixture.view(NAME, (32, 24))).contains("Loading sessions..."));
    fixture.key(NAME, "r");
    assert!(fixture.actions.try_recv().is_err());
    fixture.screen.lock().unwrap().sessions = SessionListViewState::Error {
        generation: 1,
        message: "\x1b[31moffline".into(),
    };
    assert!(text(&fixture.view(NAME, (32, 24))).contains("Sessions unavailable:offline"));
    fixture.key(NAME, "r");
    assert!(matches!(
        fixture.actions.try_recv(),
        Ok(PluginAction::RefreshSessions)
    ));
}

#[test]
fn partial_notice_survives_navigation_selection_and_resize() {
    let sessions = (0..50)
        .map(|index| ListedSession {
            machine_id: "m".into(),
            session_id: index.to_string(),
            title: format!("\x1b]0;hidden\x07\x1b[31mTitle-{index}\u{202e}"),
            endpoint: None,
            workspace_id: None,
        })
        .collect();
    let fixture = Fixture::new(ScreenSnapshot {
        sessions: SessionListViewState::Loaded {
            generation: 1,
            sessions,
            partial: true,
            workspace_filter_applied: Some(true),
        },
        machine_filter: Some("m".into()),
        ..Default::default()
    });
    for grid in GRIDS {
        fixture.view(NAME, grid);
        for key in ["home", "j", "down", "k", "up", "pagedown", "pageup", "end"] {
            fixture.key(NAME, key);
            let rows = text(&fixture.view(NAME, grid));
            assert!(rows.contains("Partial list — more sessions may exist"));
            assert!(rows.contains("Machine: m") && rows.contains("Workspace: scoped"));
            assert!(!rows.contains("hidden") && !rows.contains(['\x1b', '\u{202e}']));
            if key == "end" {
                assert!(rows.contains("> Title-49"));
            }
        }
        fixture.key(NAME, "enter");
        assert!(
            matches!(fixture.actions.try_recv(),Ok(PluginAction::Focus(session)) if session.session_id=="49")
        );
    }
    if let SessionListViewState::Loaded {
        partial,
        generation,
        ..
    } = &mut fixture.screen.lock().unwrap().sessions
    {
        *partial = false;
        *generation = 2;
    }
    fixture.key(NAME, "enter");
    assert!(fixture.actions.try_recv().is_err());
    assert!(!text(&fixture.view(NAME, (48, 12))).contains("Partial list"));
}

#[test]
fn idle_is_not_a_pending_load() {
    let fixture = Fixture::new(ScreenSnapshot::default());
    let frame = text(&fixture.view(NAME, (48, 12)));
    assert!(frame.contains("Session list not loaded") && frame.contains("Refresh"));
    fixture.key(NAME, "r");
    assert!(matches!(
        fixture.actions.try_recv(),
        Ok(PluginAction::RefreshSessions)
    ));
}

#[test]
fn mount_and_new_generation_select_the_focused_session_without_resetting_navigation() {
    let active = crate::fixture::active();
    let sessions = ["first", "ses_test", "third"].map(|id| ListedSession {
        machine_id: "m".into(),
        session_id: id.into(),
        title: id.into(),
        endpoint: Some(active.target.endpoint.clone()),
        workspace_id: None,
    });
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(active),
        sessions: SessionListViewState::Loaded {
            generation: 1,
            sessions: sessions.into(),
            partial: false,
            workspace_filter_applied: None,
        },
        ..Default::default()
    });
    let rows = || text(&fixture.view(NAME, (48, 12)));
    assert!(rows().contains("> ses_test"));
    fixture.key(NAME, "down");
    assert!(rows().contains("> third"));
    fixture.event(
        NAME,
        serde_json::json!({"type":"mount","mounted":true,
        "mount":{"surface":NAME,"key":NAME,"generation":2}}),
    );
    assert!(rows().contains("> ses_test"));
    fixture.key(NAME, "enter");
    assert!(
        matches!(fixture.actions.try_recv(), Ok(PluginAction::Focus(s)) if s.session_id == "ses_test")
    );
    if let SessionListViewState::Loaded {
        sessions,
        generation,
        ..
    } = &mut fixture.screen.lock().unwrap().sessions
    {
        sessions.swap(1, 2);
        *generation = 2;
    }
    assert!(rows().contains("> ses_test"));
    fixture.screen.lock().unwrap().active = None;
    fixture.event(
        NAME,
        serde_json::json!({"type":"mount","mounted":true,
        "mount":{"surface":NAME,"key":NAME,"generation":3}}),
    );
    assert!(rows().contains("> first"));
}
