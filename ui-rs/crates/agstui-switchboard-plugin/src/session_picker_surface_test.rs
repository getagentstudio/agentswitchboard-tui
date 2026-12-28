use super::NAME;
use crate::{
    PluginAction, ScreenSnapshot,
    fixture::{Fixture, GRIDS, text},
};
use agentstudio_gateway_contract::session_list_wire::ListedSession;
use agstui_driving_core::SessionListViewState;

#[test]
fn archived_rows_keep_ended_visible_before_long_metadata_at_narrow_widths() {
    let sessions = ["Daily fixture".to_owned(), "Very long title ".repeat(8)]
        .into_iter()
        .enumerate()
        .map(|(index, title)| ListedSession {
            session_id: format!("ses_{index}"),
            machine_id: "m".into(),
            title,
            session_state: Some("ended".into()),
            registered_at_ms: None,
            machine_label: Some("long machine ".repeat(8)),
            endpoint: Some(crate::fixture::active().target.endpoint),
            workspace_id: None,
        })
        .collect();
    let fixture = Fixture::new(ScreenSnapshot {
        sessions: SessionListViewState::Loaded {
            generation: 1,
            sessions,
            partial: false,
            workspace_filter_applied: None,
        },
        ..Default::default()
    });
    fixture.tap(NAME, "toggle-archived");
    for width in [44, 48, 50] {
        let view = fixture.view(NAME, (width, 24));
        let rows: Vec<_> = view
            .children()
            .iter()
            .filter(|row| row.id().is_some_and(|id| id.starts_with("session-")))
            .map(text)
            .collect();
        assert_eq!(rows.len(), 2);
        assert!(
            rows[0].contains("Daily fixture") && rows[0].contains("· ended"),
            "{rows:?}"
        );
        assert!(
            rows[1].contains("Very long") && rows[1].contains("· ended"),
            "{rows:?}"
        );
    }
}

#[test]
fn archived_toggle_filters_the_action_target_and_handles_an_empty_active_list() {
    let sessions = ["old", "live"].map(|id| ListedSession {
        session_id: id.into(),
        machine_id: "m".into(),
        title: id.into(),
        session_state: (id == "old").then(|| "ended".into()),
        registered_at_ms: None,
        machine_label: None,
        endpoint: None,
        workspace_id: None,
    });
    let fixture = Fixture::new(ScreenSnapshot {
        sessions: SessionListViewState::Loaded {
            generation: 1,
            sessions: sessions.into(),
            partial: false,
            workspace_filter_applied: None,
        },
        ..Default::default()
    });
    let rows = || text(&fixture.view(NAME, (48, 24)));
    assert!(rows().contains("Show archived (1)") && !rows().contains("> old"));
    let view = fixture.view(NAME, (48, 24));
    let Some(opencode_plugin_abi::Action::Command { name, input }) =
        view.children().iter().find_map(|row| match row {
            opencode_plugin_abi::v2::Node::Text {
                on_click: Some(click),
                ..
            } => Some(&click.action),
            _ => None,
        })
    else {
        panic!("missing session row action")
    };
    let (_, open) = fixture
        .registry
        .commands()
        .find(|(c, _)| &c.name == name)
        .unwrap();
    open(
        opencode_plugin_abi::Registered::new("host", None)
            .setup()
            .host(),
        input.as_deref(),
    );
    assert!(
        matches!(fixture.actions.try_recv(),Ok(PluginAction::Focus(s)) if s.session_id=="live")
    );
    fixture.key(NAME, "enter");
    assert!(
        matches!(fixture.actions.try_recv(),Ok(PluginAction::Focus(s)) if s.session_id=="live")
    );
    if let SessionListViewState::Loaded {
        sessions,
        generation,
        ..
    } = &mut fixture.screen.lock().unwrap().sessions
    {
        sessions.pop();
        *generation += 1;
    }
    assert!(rows().contains("No sessions"));
    fixture.key(NAME, "enter");
    assert!(fixture.actions.try_recv().is_err());
    fixture.tap(NAME, "toggle-archived");
    assert!(rows().contains("> old") && rows().contains("Hide archived"));
    fixture.key(NAME, "enter");
    assert!(matches!(fixture.actions.try_recv(),Ok(PluginAction::Focus(s)) if s.session_id=="old"));
}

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
    fixture.tap(NAME, "refresh-list");
    assert!(fixture.actions.try_recv().is_err());
    fixture.screen.lock().unwrap().sessions = SessionListViewState::Error {
        generation: 1,
        message: "\x1b[31moffline".into(),
    };
    assert!(text(&fixture.view(NAME, (32, 24))).contains("Sessions unavailable:offline"));
    fixture.tap(NAME, "refresh-list");
    assert!(matches!(
        fixture.actions.try_recv(),
        Ok(PluginAction::RefreshSessions)
    ));
}

#[test]
fn partial_notice_survives_navigation_selection_and_resize() {
    let sessions = (0..50)
        .map(|index| ListedSession {
            session_state: None,
            registered_at_ms: None,
            machine_label: None,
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
    fixture.tap(NAME, "refresh-list");
    assert!(matches!(
        fixture.actions.try_recv(),
        Ok(PluginAction::RefreshSessions)
    ));
}

#[test]
fn mount_and_new_generation_select_the_focused_session_without_resetting_navigation() {
    let active = crate::fixture::active();
    let sessions = ["first", "ses_test", "third"].map(|id| ListedSession {
        session_state: None,
        registered_at_ms: None,
        machine_label: None,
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

#[test]
fn picker_uses_short_fallbacks_and_harness_badges_on_every_grid() {
    let mut session = ListedSession {
        session_id: "abcde123-1000-4000-9000-a123456789ab".into(),
        machine_id: "12345678-1000-7000-9000-b987654321cd".into(),
        endpoint: Some(crate::fixture::active().target.endpoint),
        workspace_id: None,
        title: "  \x1b[31m".into(),
        session_state: Some("active".into()),
        registered_at_ms: Some(100),
        machine_label: Some("\x1b[31mthis-mac".into()),
    };
    for (endpoint, badge) in [
        ("codex-local", "codex"),
        ("claude-local", "claude"),
        ("antigravity-local", "agy"),
        ("cursor-local", "cursor"),
    ] {
        session.endpoint.as_mut().unwrap().endpoint_id = endpoint.into();
        let fixture = Fixture::new(ScreenSnapshot {
            sessions: SessionListViewState::Loaded {
                generation: 1,
                sessions: vec![session.clone()],
                partial: false,
                workspace_filter_applied: None,
            },
            ..Default::default()
        });
        for grid in GRIDS {
            let view = text(&fixture.view(NAME, grid));
            assert!(view.contains(&format!("> 456789ab  [{badge}]")), "{view}");
            assert!(!view.contains(&session.machine_id) && !view.contains(&session.session_id));
            if grid.0 >= 48 {
                assert!(view.contains("this Mac · active"), "{view}");
            }
            if grid.0 == 32 {
                assert!(view.contains('…'), "{view}");
            }
        }
    }
    session.machine_label = None;
    session.title = "Terminal".into();
    assert_eq!(
        super::session_row(&session),
        "Terminal  [cursor]  654321cd · active"
    );
}

#[test]
fn same_second_untitled_sessions_show_distinct_trailing_ids() {
    let session = |id: &str| ListedSession {
        session_id: id.into(),
        machine_id: "01a2a0dd-0000-7000-8000-00000000cafe".into(),
        endpoint: Some(crate::fixture::active().target.endpoint),
        workspace_id: None,
        title: String::new(),
        session_state: None,
        registered_at_ms: None,
        machine_label: None,
    };
    let first = super::session_row(&session("01a2a0dd-1234-7000-8000-1111aaaa2222"));
    let second = super::session_row(&session("01a2a0dd-1234-7000-8000-9999bbbb8888"));
    assert!(first.starts_with("aaaa2222  ["), "{first}");
    assert!(second.starts_with("bbbb8888  ["), "{second}");
    assert!(first.ends_with("  0000cafe") && second.ends_with("  0000cafe"));
    assert!(!first.contains("01a2a0dd") && !second.contains("01a2a0dd"));
}

#[test]
fn waits_come_first_on_every_grid_and_enter_uses_the_painted_target() {
    use agentstudio_gateway_contract::session_contract::{EndpointRef, SessionRef};
    use agstui_driving_core::TabMark;
    let endpoint = EndpointRef {
        endpoint_id: "codex-local".into(),
        service_id: "00000000-0000-0000-0000-000000000001".into(),
    };
    let target = |id: &str| SessionRef {
        endpoint: endpoint.clone(),
        session_id: id.into(),
    };
    let sessions = ["writing", "review", "ended", "remote"].map(|id| ListedSession {
        session_id: id.into(),
        title: id.into(),
        endpoint: Some(endpoint.clone()),
        machine_id: "m".into(),
        machine_label: None,
        session_state: None,
        registered_at_ms: None,
        workspace_id: None,
    });
    let mut snap = ScreenSnapshot {
        sessions: SessionListViewState::Loaded {
            generation: 1,
            sessions: sessions.into(),
            partial: false,
            workspace_filter_applied: None,
        },
        ..Default::default()
    };
    snap.set_background(
        [
            (target("writing"), TabMark::Running),
            (target("review"), TabMark::Waiting),
            (target("ended"), TabMark::Done),
            (target("remote"), TabMark::Elsewhere),
        ]
        .into(),
    );
    assert_eq!(snap.waiting_line().unwrap(), "“review” needs you");
    let fixture = Fixture::new(snap);
    for grid in [(48, 24), (80, 30), (120, 36)] {
        let frame = text(&fixture.view(NAME, grid));
        assert!(
            frame.find("review").unwrap() < frame.find("writing").unwrap(),
            "{frame}"
        );
        for label in ["needs you", "running", "done", "not followed here"] {
            assert!(frame.contains(label), "{frame}");
        }
    }
    {
        let mut snap = fixture.screen.lock().unwrap();
        snap.set_background(
            [
                (target("writing"), TabMark::Waiting),
                (target("remote"), TabMark::Waiting),
            ]
            .into(),
        );
        assert_eq!(snap.waiting_line().unwrap(), "2 chats need you");
    }
    fixture.key(NAME, "enter");
    assert!(
        matches!(fixture.actions.try_recv(),Ok(PluginAction::Focus(s)) if s.session_id=="review")
    );
}
