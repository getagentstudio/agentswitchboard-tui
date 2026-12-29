use super::NAME;
use crate::{
    PluginAction, ScreenSnapshot,
    fixture::{Fixture, active, text},
};
use agentstudio_gateway_contract::session_read_wire::SearchReply;
use serde_json::json;

#[test]
fn search_rejects_late_results_and_jumps_to_the_selected_match() {
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(active()),
        ..Default::default()
    });
    for query in ["earlier", "word"] {
        fixture.event(NAME, json!({"type":"change","node":"query","text":query}));
        fixture.key(NAME, "enter");
        // Typing over a search on its way cancels it first.
        let sent = std::iter::from_fn(|| fixture.actions.try_recv().ok()).last();
        assert!(
            matches!(sent, Some(PluginAction::Search { arguments, .. }) if arguments.words.as_str() == query)
        );
    }
    let state = fixture.handle.state();
    state.finish_search(1, Err("late".into()));
    assert!(text(&fixture.view(NAME, (32, 24))).contains("Searching..."));
    let hits = ["one", "two"].map(|id| {
        json!({
            "target":active().target,
            "hit":{"historyId":"h","itemId":id,"place":"3","revision":"4"},
            "matchedField":"userMessage","snippet":format!("\x1b[31m{id}")
        })
    });
    state.finish_search(
        2,
        Ok(serde_json::from_value(json!({"kind":"ok","hits":hits,"truncated":false})).unwrap()),
    );
    let rows = text(&fixture.view(NAME, (32, 24)));
    assert!(!rows.contains("Reload live tail") && !rows.contains('\x1b'));
    fixture.key(NAME, "down");
    fixture.key(NAME, "enter");
    assert!(
        matches!(fixture.actions.try_recv(),Ok(PluginAction::Around{hit,..}) if hit.item_id=="two")
    );
    fixture
        .screen
        .lock()
        .unwrap()
        .active
        .as_mut()
        .unwrap()
        .newer_trimmed = true;
    assert!(!text(&fixture.view(NAME, (48, 12))).contains("Reload live tail"));
    fixture.tap(NAME, "through-hit");
    assert!(
        matches!(fixture.actions.try_recv(),Ok(PluginAction::NewestThroughHit{hit,..}) if hit.item_id=="two")
    );
}

fn found(depths: &[Option<u32>]) -> Fixture {
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(active()),
        ..Default::default()
    });
    fixture.event(NAME, json!({"type":"submit","node":"query","text":"word"}));
    fixture.actions.try_recv().unwrap();
    let hits: Vec<_> = depths
        .iter()
        .enumerate()
        .map(|(index, depth)| {
            let mut hit = json!({
                "target":active().target, "matchedField":"userMessage",
                "snippet":format!("match {index}"),
                "hit":{"historyId":"h","itemId":format!("m{index}"),"place":"3","revision":"4"}
            });
            if let Some(depth) = depth {
                hit["depthAtCut"] = json!(depth);
            }
            hit
        })
        .collect();
    let reply = json!({"kind":"ok","hits":hits,"truncated":false});
    fixture
        .handle
        .state()
        .finish_search(1, Ok(serde_json::from_value(reply).unwrap()));
    fixture
}

/// Catches a hit past the limit sent to the gateway, one within it refused, and a refusal
/// without a reason. Every grid shows the reason whole.
#[test]
fn a_hit_past_the_limit_is_not_opened_and_the_dialog_says_why() {
    for grid in crate::fixture::GRIDS {
        for (depth, openable) in [
            (Some(1), true),
            (Some(600), true),
            (Some(601), false),
            (Some(u32::MAX), false),
            // The Router's own hits carry no depth: the gateway decides.
            (None, true),
        ] {
            let fixture = found(&[Some(1), depth]);
            fixture.view(NAME, grid);
            fixture.key(NAME, "down");
            let shown = text(&fixture.view(NAME, grid));
            assert_eq!(
                shown.contains("Too deep for the live transcript"),
                !openable,
                "{shown}"
            );
            assert_eq!(shown.contains("over 600"), !openable, "{shown}");
            fixture.tap(NAME, "through-hit");
            let sent = fixture.actions.try_recv();
            if openable {
                assert!(
                    matches!(sent, Ok(PluginAction::NewestThroughHit { hit, .. }) if hit.item_id == "m1")
                );
            } else {
                assert!(sent.is_err(), "a hit too deep was asked for");
                fixture.key(NAME, "enter");
                assert!(
                    matches!(fixture.actions.try_recv(), Ok(PluginAction::Around { .. })),
                    "its surroundings still open"
                );
            }
        }
    }
}

/// Catches a search left running after the words it was for changed.
#[test]
fn typing_more_cancels_the_search_on_its_way() {
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(active()),
        ..Default::default()
    });
    let words = |text: &str| json!({"type":"change","node":"query","text":text});
    fixture.event(NAME, words("build"));
    assert!(fixture.actions.try_recv().is_err(), "nothing to cancel");
    fixture.key(NAME, "enter");
    assert!(matches!(
        fixture.actions.try_recv(),
        Ok(PluginAction::Search { .. })
    ));
    fixture.event(NAME, words("builds"));
    assert!(matches!(
        fixture.actions.try_recv(),
        Ok(PluginAction::CancelSearch)
    ));
    fixture.event(NAME, words("builds"));
    assert!(fixture.actions.try_recv().is_err(), "cancelled once");
}

/// Catches a search left running, or still shown as running, after its dialog closed.
#[test]
fn closing_the_dialog_cancels_the_search_on_its_way() {
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(active()),
        ..Default::default()
    });
    let closed = || fixture.event(NAME, json!({"type":"closed","surface":NAME}));
    closed();
    assert!(fixture.actions.try_recv().is_err(), "nothing to cancel");
    fixture.event(NAME, json!({"type":"submit","node":"query","text":"build"}));
    fixture.actions.try_recv().unwrap();
    closed();
    assert!(matches!(
        fixture.actions.try_recv(),
        Ok(PluginAction::CancelSearch)
    ));
    assert!(text(&fixture.view(NAME, (48, 12))).contains("Enter to search"));
    closed();
    assert!(fixture.actions.try_recv().is_err(), "cancelled once");
}

#[test]
fn empty_reply_and_failure_render_distinctly() {
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(active()),
        ..Default::default()
    });
    for (generation, reply, label) in [
        (
            1,
            Ok(SearchReply::Ok {
                hits: vec![],
                truncated: false,
            }),
            "No matches",
        ),
        (2, Err("offline".into()), "Error: offline"),
    ] {
        fixture.event(NAME, json!({"type":"submit","node":"query","text":"hello"}));
        fixture.handle.state().finish_search(generation, reply);
        assert!(text(&fixture.view(NAME, (48, 12))).contains(label));
    }
}

#[test]
fn empty_enter_makes_no_request_and_search_has_a_frame() {
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(active()),
        ..Default::default()
    });
    for text_in in ["", "   "] {
        fixture.event(NAME, json!({"type":"submit","node":"query","text":text_in}));
        assert!(fixture.actions.try_recv().is_err());
        for grid in [(48, 24), (80, 30), (120, 36)] {
            let node = fixture.view(NAME, grid);
            assert!(matches!(
                node,
                opencode_plugin_abi::v2::Node::Box {
                    border: Some(_),
                    ..
                }
            ));
            assert!(text(&node).contains("Type what you look for."));
            assert!(!text(&node).contains("bytes"));
        }
    }
}

#[test]
fn a_pre_focus_backspace_updates_only_the_saved_query() {
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(active()),
        ..Default::default()
    });
    fixture.event(NAME, json!({"type":"change","node":"query","text":"work"}));
    assert_eq!(
        fixture.key(NAME, "backspace"),
        opencode_plugin_abi::interact::Handled::Consume
    );
    assert_eq!(fixture.handle.state().interaction().query, "wor");
}
#[test]
fn tapping_through_opens_exactly_the_selected_hit_at_both_widths() {
    for width in [38, 120] {
        let f = found(&[Some(22), Some(15)]);
        f.view(NAME, (width, 24));
        f.key(NAME, "down");
        let shown = f.view(NAME, (width, 24));
        assert!(shown.children().iter().any(
            |row| row.id() == Some("through-hit") && text(row).contains("Open through latest")
        ));
        f.tap(NAME, "through-hit");
        assert!(
            matches!(f.actions.try_recv(),Ok(PluginAction::NewestThroughHit{hit,..}) if hit.item_id=="m1")
        );
        assert!(f.actions.try_recv().is_err());
    }
}
